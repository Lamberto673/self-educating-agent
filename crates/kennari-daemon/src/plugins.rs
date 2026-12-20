//! External stdio **MCP plugins**, configured in `~/.kennari/plugins.json`.
//!
//! The file is a JSON array (or `{"plugins":[…]}`) of `{name, command, args, env, cwd, enabled}`.
//! Each *enabled* plugin is spawned as a stdio MCP server (newline-delimited JSON-RPC 2.0) and
//! driven through `initialize` → `notifications/initialized` → `tools/list`. Discovered tools are
//! advertised to the model as `mcp__<plugin>__<tool>` and invoked with `tools/call`.
//!
//! Plugins can never block startup: the file is optional (missing/malformed → empty registry),
//! every plugin connects concurrently in the background under a strict timeout, and a broken one
//! is reported as `error` while the rest keep working. Calls are routed through the Risk Gate by
//! `policy::score_tool_call` (`External` tier by default).

use kennari_protocol::PluginInfo;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{watch, Mutex, RwLock};
use tokio_util::sync::CancellationToken;

/// Prefix of every plugin tool name exposed to the model.
pub const TOOL_PREFIX: &str = "mcp__";
/// Per-plugin budget for spawn + `initialize` + `tools/list` (`KENNARI_MCP_TIMEOUT_MS` overrides).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Budget for one `tools/call`.
const CALL_TIMEOUT: Duration = Duration::from_secs(120);
const PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Deserialize)]
struct RawPlugin {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Raw {
    List(Vec<RawPlugin>),
    Wrapped { plugins: Vec<RawPlugin> },
}

/// Default registry path: `~/.kennari/plugins.json`.
pub fn default_path() -> PathBuf {
    match std::env::var_os("HOME") {
        Some(h) => PathBuf::from(h).join(".kennari").join("plugins.json"),
        None => PathBuf::from(".kennari").join("plugins.json"),
    }
}

fn which(name: &str) -> bool {
    if name.contains('/') {
        return Path::new(name).exists();
    }
    let path = std::env::var("PATH").unwrap_or_default();
    path.split(':').any(|d| Path::new(d).join(name).exists())
}

fn parse_raw(path: &Path) -> Vec<RawPlugin> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    match serde_json::from_str::<Raw>(&text) {
        Ok(Raw::List(v)) => v,
        Ok(Raw::Wrapped { plugins }) => plugins,
        Err(_) => Vec::new(),
    }
}

/// Load the passive registry from the default path (no processes are spawned).
#[allow(dead_code)]
pub fn load() -> Vec<PluginInfo> {
    load_from(&default_path())
}

/// Passive registry: `disabled` when not enabled, `error` when the command is missing from `PATH`,
/// else `active` (configured; not yet connected). Missing/unreadable/malformed → empty list.
pub fn load_from(path: &Path) -> Vec<PluginInfo> {
    parse_raw(path)
        .into_iter()
        .map(|p| {
            let status = if !p.enabled {
                "disabled"
            } else if which(&p.command) {
                "active"
            } else {
                "error"
            };
            PluginInfo {
                name: p.name,
                command: p.command,
                enabled: p.enabled,
                status: status.to_string(),
                ..Default::default()
            }
        })
        .collect()
}

// -------------------------------------------------------------------------------------------
// MCP stdio client
// -------------------------------------------------------------------------------------------

struct Io {
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

/// One live stdio MCP server.
struct McpServer {
    io: Mutex<Io>,
    child: StdMutex<Child>,
    pid: Option<u32>,
    next_id: AtomicU64,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        if let Some(pid) = self.pid {
            // SAFETY: signal the process group created with `process_group(0)` at spawn.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

impl McpServer {
    fn spawn(spec: &RawPlugin) -> Result<Self, String> {
        if !which(&spec.command) {
            return Err(format!("command not found: {}", spec.command));
        }
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .envs(&spec.env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .process_group(0)
            .kill_on_drop(true);
        if let Some(cwd) = spec.cwd.as_deref().filter(|c| !c.is_empty()) {
            cmd.current_dir(cwd);
        }
        let mut child = cmd.spawn().map_err(|e| format!("spawn failed: {}", e))?;
        let pid = child.id();
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        Ok(McpServer {
            io: Mutex::new(Io {
                stdin,
                lines: BufReader::new(stdout).lines(),
            }),
            child: StdMutex::new(child),
            pid,
            next_id: AtomicU64::new(1),
        })
    }

    fn alive(&self) -> bool {
        match self.child.lock() {
            Ok(mut c) => matches!(c.try_wait(), Ok(None)),
            Err(_) => false,
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({"jsonrpc": "2.0", "method": method, "params": params});
        let mut io = self.io.lock().await;
        write_line(&mut io.stdin, &msg).await
    }

    /// Send one JSON-RPC request and wait for its response, bounded by `timeout` and (optionally)
    /// `cancel`. Unrelated notifications and responses with other ids are skipped.
    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let msg = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let never = CancellationToken::new();
        let cancel = cancel.unwrap_or(&never);
        let work = async {
            let mut io = self.io.lock().await;
            write_line(&mut io.stdin, &msg).await?;
            loop {
                let line = io
                    .lines
                    .next_line()
                    .await
                    .map_err(|e| format!("read failed: {}", e))?
                    .ok_or_else(|| "server closed stdout".to_string())?;
                let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                    continue; // tolerate stray non-JSON output
                };
                // A server→client request: answer politely so the server never stalls on us.
                if let (Some(m), Some(rid)) = (v.get("method").and_then(Value::as_str), v.get("id")) {
                    let reply = if m == "ping" {
                        json!({"jsonrpc": "2.0", "id": rid, "result": {}})
                    } else {
                        json!({"jsonrpc": "2.0", "id": rid, "error": {"code": -32601, "message": "method not supported"}})
                    };
                    write_line(&mut io.stdin, &reply).await?;
                    continue;
                }
                if v.get("id").and_then(Value::as_u64) != Some(id) {
                    continue;
                }
                if let Some(err) = v.get("error") {
                    let m = err.get("message").and_then(Value::as_str).unwrap_or("error");
                    return Err(format!("{} (rpc error)", m));
                }
                return Ok(v.get("result").cloned().unwrap_or(Value::Null));
            }
        };
        tokio::select! {
            r = tokio::time::timeout(timeout, work) => match r {
                Ok(r) => r,
                Err(_) => Err(format!("{} timed out after {}ms", method, timeout.as_millis())),
            },
            _ = cancel.cancelled() => Err("cancelled".to_string()),
        }
    }
}

async fn write_line(stdin: &mut ChildStdin, msg: &Value) -> Result<(), String> {
    let mut s = msg.to_string();
    s.push('\n');
    stdin.write_all(s.as_bytes()).await.map_err(|e| format!("write failed: {}", e))?;
    stdin.flush().await.map_err(|e| format!("flush failed: {}", e))
}

/// A tool discovered via `tools/list`.
#[derive(Debug, Clone)]
struct McpTool {
    /// Name the model sees: `mcp__<plugin>__<tool>`.
    qualified: String,
    /// The server's own tool name (used for `tools/call`).
    name: String,
    description: String,
    schema: Value,
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect()
}

/// `mcp__<plugin>__<tool>`, capped at 64 chars (the OpenAI-style tool-name limit).
pub fn qualified_name(plugin: &str, tool: &str) -> String {
    let mut q = format!("{}{}__{}", TOOL_PREFIX, sanitize(plugin), sanitize(tool));
    q.truncate(64);
    q
}

/// Spawn + handshake + discover tools for one plugin (the caller applies the timeout).
async fn connect_one(spec: &RawPlugin, timeout: Duration) -> Result<(Arc<McpServer>, Vec<McpTool>), String> {
    let server = Arc::new(McpServer::spawn(spec)?);
    server
        .request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": {"name": "kennari", "version": env!("CARGO_PKG_VERSION")}
            }),
            timeout,
            None,
        )
        .await?;
    server.notify("notifications/initialized", json!({})).await?;

    let mut tools = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..10 {
        let params = match &cursor {
            Some(c) => json!({"cursor": c}),
            None => json!({}),
        };
        let res = server.request("tools/list", params, timeout, None).await?;
        for t in res.get("tools").and_then(Value::as_array).into_iter().flatten() {
            let Some(name) = t.get("name").and_then(Value::as_str) else { continue };
            tools.push(McpTool {
                qualified: qualified_name(&spec.name, name),
                name: name.to_string(),
                description: t.get("description").and_then(Value::as_str).unwrap_or("").to_string(),
                schema: t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
            });
        }
        cursor = res.get("nextCursor").and_then(Value::as_str).map(str::to_string);
        if cursor.is_none() || tools.len() >= 500 {
            break;
        }
    }
    Ok((server, tools))
}

/// Flatten an MCP `tools/call` result into `(success, text)`.
fn render_call_result(res: &Value) -> (bool, String) {
    let is_err = res.get("isError").and_then(Value::as_bool).unwrap_or(false);
    let mut parts: Vec<String> = Vec::new();
    for item in res.get("content").and_then(Value::as_array).into_iter().flatten() {
        match item.get("type").and_then(Value::as_str) {
            Some("text") => parts.push(item.get("text").and_then(Value::as_str).unwrap_or("").to_string()),
            Some(other) => parts.push(format!("[{} content omitted]", other)),
            None => {}
        }
    }
    if parts.is_empty() {
        if let Some(s) = res.get("structuredContent") {
            parts.push(s.to_string());
        }
    }
    (!is_err, parts.join("\n"))
}

// -------------------------------------------------------------------------------------------
// Hub: the daemon-wide registry
// -------------------------------------------------------------------------------------------

struct Entry {
    spec: RawPlugin,
    status: &'static str,
    detail: String,
    server: Option<Arc<McpServer>>,
    tools: Vec<McpTool>,
}

/// Daemon-wide plugin registry with live status.
pub struct Hub {
    entries: RwLock<Vec<Entry>>,
    ready: watch::Sender<bool>,
}

impl Hub {
    /// Parse `path` (never spawns). Enabled plugins start as `connecting`.
    pub fn from_path(path: &Path) -> Arc<Hub> {
        let entries = parse_raw(path)
            .into_iter()
            .map(|spec| Entry {
                status: if spec.enabled { "connecting" } else { "disabled" },
                detail: String::new(),
                server: None,
                tools: Vec::new(),
                spec,
            })
            .collect();
        let (ready, _) = watch::channel(false);
        Arc::new(Hub {
            entries: RwLock::new(entries),
            ready,
        })
    }

    /// Connect every enabled plugin concurrently, each bounded by `timeout`. Always finishes
    /// (and flips `ready`) within roughly `timeout`, however broken the plugins are.
    pub async fn connect_all(self: &Arc<Self>, timeout: Duration) {
        let specs: Vec<(usize, RawPlugin)> = {
            let e = self.entries.read().await;
            e.iter()
                .enumerate()
                .filter(|(_, e)| e.spec.enabled)
                .map(|(i, e)| (i, e.spec.clone()))
                .collect()
        };
        let mut set = tokio::task::JoinSet::new();
        for (i, spec) in specs {
            set.spawn(async move {
                let r = match tokio::time::timeout(timeout + Duration::from_millis(200), connect_one(&spec, timeout)).await {
                    Ok(r) => r,
                    Err(_) => Err(format!("connect timed out after {}ms", timeout.as_millis())),
                };
                (i, r)
            });
        }
        while let Some(joined) = set.join_next().await {
            let Ok((i, result)) = joined else { continue };
            let mut e = self.entries.write().await;
            match result {
                Ok((server, tools)) => {
                    e[i].status = "connected";
                    e[i].server = Some(server);
                    e[i].tools = tools;
                }
                Err(msg) => {
                    e[i].status = "error";
                    e[i].detail = msg;
                }
            }
        }
        let _ = self.ready.send(true);
    }

    /// Wait (bounded) until the initial `connect_all` has finished.
    pub async fn wait_ready(&self, max: Duration) {
        let mut rx = self.ready.subscribe();
        let _ = tokio::time::timeout(max, rx.wait_for(|v| *v)).await;
    }

    /// Live status snapshot (a connected server whose process has since died reads `error`).
    pub async fn infos(&self) -> Vec<PluginInfo> {
        self.entries
            .read()
            .await
            .iter()
            .map(|e| {
                let (mut status, mut detail) = (e.status, e.detail.clone());
                if let Some(s) = &e.server {
                    if !s.alive() {
                        status = "error";
                        detail = "server process exited".to_string();
                    }
                }
                PluginInfo {
                    name: e.spec.name.clone(),
                    command: e.spec.command.clone(),
                    enabled: e.spec.enabled,
                    status: status.to_string(),
                    tools: if status == "connected" { e.tools.len() } else { 0 },
                    detail,
                }
            })
            .collect()
    }

    /// OpenAI-style tool definitions for every discovered MCP tool of a live server.
    pub async fn tool_specs(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for e in self.entries.read().await.iter() {
            if e.status != "connected" || !e.server.as_ref().map(|s| s.alive()).unwrap_or(false) {
                continue;
            }
            for t in &e.tools {
                out.push(json!({
                    "type": "function",
                    "function": {
                        "name": t.qualified,
                        "description": format!("[plugin {}] {}", e.spec.name, t.description).trim().to_string(),
                        "parameters": t.schema,
                    }
                }));
            }
        }
        out
    }

    /// Invoke a discovered tool. Returns `(success, output)`; never panics or hangs past the
    /// call timeout or `cancel`.
    pub async fn call(&self, qualified: &str, args: &Value, cancel: &CancellationToken) -> (bool, String) {
        let found = {
            let entries = self.entries.read().await;
            entries.iter().find_map(|e| {
                let t = e.tools.iter().find(|t| t.qualified == qualified)?;
                Some((e.server.clone()?, t.name.clone(), e.spec.name.clone()))
            })
        };
        let Some((server, tool, plugin)) = found else {
            return (false, format!("no plugin tool named `{}`", qualified));
        };
        if !server.alive() {
            return (false, format!("plugin `{}` is not running", plugin));
        }
        let args = if args.is_object() { args.clone() } else { json!({}) };
        match server
            .request("tools/call", json!({"name": tool, "arguments": args}), CALL_TIMEOUT, Some(cancel))
            .await
        {
            Ok(res) => render_call_result(&res),
            Err(e) => (false, format!("plugin `{}`: {}", plugin, e)),
        }
    }
}

/// Connect timeout from `KENNARI_MCP_TIMEOUT_MS`, else [`DEFAULT_CONNECT_TIMEOUT`].
pub fn connect_timeout() -> Duration {
    std::env::var("KENNARI_MCP_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map(Duration::from_millis)
        .unwrap_or(DEFAULT_CONNECT_TIMEOUT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("kennari-{}-{}", name, std::process::id()))
    }

    #[test]
    fn missing_file_is_graceful() {
        let missing = std::env::temp_dir().join("kennari-plugins-does-not-exist-xyz.json");
        assert!(load_from(&missing).is_empty());
    }

    #[test]
    fn malformed_file_is_graceful() {
        let p = std::env::temp_dir().join(format!("kennari-plugins-bad-{}.json", std::process::id()));
        std::fs::write(&p, "{ not valid json ]").unwrap();
        assert!(load_from(&p).is_empty());
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn parses_status() {
        let p = std::env::temp_dir().join(format!("kennari-plugins-{}.json", std::process::id()));
        std::fs::write(
            &p,
            r#"[
                {"name":"lint","command":"sh","enabled":true},
                {"name":"off","command":"sh","enabled":false},
                {"name":"ghost","command":"definitely-not-a-real-binary-xyz","enabled":true}
            ]"#,
        )
        .unwrap();
        let plugins = load_from(&p);
        assert_eq!(plugins.len(), 3);
        assert_eq!(plugins[0].status, "active");
        assert_eq!(plugins[1].status, "disabled");
        assert_eq!(plugins[2].status, "error");
        std::fs::remove_file(&p).ok();
    }

    #[test]
    fn accepts_wrapped_object() {
        let p = std::env::temp_dir().join(format!("kennari-plugins-wrap-{}.json", std::process::id()));
        std::fs::write(&p, r#"{"plugins":[{"name":"a","command":"sh","enabled":true}]}"#).unwrap();
        assert_eq!(load_from(&p).len(), 1);
        std::fs::remove_file(&p).ok();
    }

    /// A minimal stdio MCP server in POSIX sh: answers initialize / tools/list / tools/call (the
    /// call result echoes the request line, quotes stripped) and ignores notifications.
    const MOCK_MCP: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{}},"serverInfo":{"name":"mock","version":"0"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","description":"Echo text","inputSchema":{"type":"object","properties":{"text":{"type":"string"}}}},{"name":"add","description":"Add numbers"}]}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      echoed=$(printf '%s' "$line" | tr -d '"\\')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"pong %s"}],"isError":false}}\n' "$id" "$echoed" ;;
  esac
done
"#;

    fn write_config(name: &str, mock: &Path) -> PathBuf {
        let cfg = json!({"plugins": [
            {"name": "mock", "command": "sh", "args": [mock.to_string_lossy()], "enabled": true},
            {"name": "hung", "command": "sh", "args": ["-c", "sleep 30"], "enabled": true},
            {"name": "ghost", "command": "definitely-not-a-real-binary-xyz", "enabled": true},
            {"name": "off", "command": "sh", "enabled": false}
        ]});
        let p = tmp(name);
        std::fs::write(&p, cfg.to_string()).unwrap();
        p
    }

    #[tokio::test]
    async fn mock_stdio_mcp_discovery_call_and_broken_plugins_never_block() {
        let mock = tmp("mock-mcp.sh");
        std::fs::write(&mock, MOCK_MCP).unwrap();
        let cfg = write_config("mcp-plugins.json", &mock);

        let hub = Hub::from_path(&cfg);
        // Before connecting, enabled plugins read `connecting` and disabled ones `disabled`.
        let pre = hub.infos().await;
        assert_eq!(pre[0].status, "connecting");
        assert_eq!(pre[3].status, "disabled");

        let started = Instant::now();
        hub.connect_all(Duration::from_millis(600)).await;
        assert!(started.elapsed() < Duration::from_secs(3), "broken plugins blocked startup: {:?}", started.elapsed());
        hub.wait_ready(Duration::from_millis(10)).await;

        let infos = hub.infos().await;
        assert_eq!((infos[0].status.as_str(), infos[0].tools), ("connected", 2), "{:?}", infos[0]);
        assert_eq!(infos[1].status, "error");
        assert!(infos[1].detail.contains("timed out"), "{:?}", infos[1]);
        assert_eq!(infos[2].status, "error");
        assert!(infos[2].detail.contains("command not found"), "{:?}", infos[2]);
        assert_eq!(infos[3].status, "disabled");

        // Discovered tools are advertised with qualified names and a JSON schema.
        let specs = hub.tool_specs().await;
        let names: Vec<&str> = specs.iter().map(|s| s["function"]["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["mcp__mock__echo", "mcp__mock__add"]);
        assert_eq!(specs[0]["function"]["parameters"]["properties"]["text"]["type"], "string");
        assert_eq!(specs[1]["function"]["parameters"]["type"], "object"); // default schema

        // tools/call round-trips arguments to the server and returns its text.
        let token = CancellationToken::new();
        let (ok, out) = hub.call("mcp__mock__echo", &json!({"text": "hi"}), &token).await;
        assert!(ok, "{}", out);
        assert!(out.starts_with("pong ") && out.contains("name:echo") && out.contains("text:hi"), "{}", out);

        let (ok, out) = hub.call("mcp__mock__nope", &json!({}), &token).await;
        assert!(!ok && out.contains("no plugin tool"), "{}", out);

        std::fs::remove_file(&mock).ok();
        std::fs::remove_file(&cfg).ok();
    }

    #[tokio::test]
    async fn plugin_call_honours_cancel() {
        // A server that completes the handshake but never answers tools/call.
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
    *'"method":"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"slow"}]}}\n' "$id" ;;
  esac
done
"#;
        let mock = tmp("slow-mcp.sh");
        std::fs::write(&mock, script).unwrap();
        let cfg = tmp("slow-plugins.json");
        std::fs::write(
            &cfg,
            json!([{"name":"slow","command":"sh","args":[mock.to_string_lossy()],"enabled":true}]).to_string(),
        )
        .unwrap();
        let hub = Hub::from_path(&cfg);
        hub.connect_all(Duration::from_secs(2)).await;
        assert_eq!(hub.infos().await[0].status, "connected");

        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t2.cancel();
        });
        let started = Instant::now();
        let (ok, out) = hub.call("mcp__slow__slow", &json!({}), &token).await;
        assert!(!ok && out.contains("cancelled"), "{}", out);
        assert!(started.elapsed() < Duration::from_millis(500), "{:?}", started.elapsed());
        std::fs::remove_file(&mock).ok();
        std::fs::remove_file(&cfg).ok();
    }

    #[test]
    fn qualified_names_are_sanitized_and_capped() {
        assert_eq!(qualified_name("my plugin", "do.thing"), "mcp__my_plugin__do_thing");
        assert!(qualified_name(&"p".repeat(40), &"t".repeat(40)).len() <= 64);
    }
}
