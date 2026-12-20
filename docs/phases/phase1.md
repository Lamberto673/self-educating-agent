
---

### `docs/phases/phase1.md`

```markdown
# Phase 1 — Foundation (`kennari-protocol`, `kennari-exec`, `kennari-daemon`)

**Goal:** Stand up a clean, tested Rust daemon on `/tmp/kennari-daemon.sock` with dynamic-`cwd` tools, safe background process supervision, OpenRouter failover, a 4-tier Risk Gate defaulting to `Autopilot`, and a 50-step agent loop.

**Scope guard:** Do **not** build the TUI (`kennari-cli`), vision sidecar (`kennari-vision`), or desktop automation yet. Do **not** touch `/home/hermes/hermes-core/crates/*`.

## Checklist

### 1. Workspace Scaffold
- [x] Create `/home/hermes/hermes-core/kennari/Cargo.toml` with members:
  - `crates/kennari-protocol`
  - `crates/kennari-exec`
  - `crates/kennari-daemon`
- [x] Ensure `../Cargo.toml` is untouched and this workspace builds independently.

### 2. `crates/kennari-protocol` (`src/lib.rs`)
- [x] `Mode`: `Autopilot` (default), `Copilot`, `Mentor`.
- [x] `RiskTier`: `Safe` (0–20), `Workspace` (21–45), `External` (46–75), `ThinkTwice` (76–100).
- [x] `RiskReport { score: u8, tier: RiskTier, target: String, reason: String, impact: String }`.
- [x] `Decision`: `AllowOnce`, `AllowSession`, `Abort`.
- [x] `ClientCmd`: `StartSession`, `SendTurn`, `ApproveAction`, `CancelTurn`, `SetMode`, `ListProcesses`, `StopProcess`.
- [x] `DaemonEvent`: `SessionReady`, `PlanSummary`, `ThinkingDelta`, `ToolStarted`, `ToolOutputChunk`, `ToolFinished`, `ThinkTwicePrompt`, `FallbackNotice`, `AssistantDelta`, `TurnComplete`, `ProcessInfo`, `Error`.
- [x] Newline-delimited JSON framing helper (encode/decode).

### 3. `crates/kennari-exec`
- [x] `src/tools.rs`: Implement `list_dir`, `search_files`, `read_file`, `write_file`, `patch_file`, `run_shell` (streaming stdout/stderr line-by-line).
- [x] Accept session `cwd: PathBuf` on every call; work cleanly in empty or non-git directories.
- [x] `src/supervisor.rs`: Implement `run_background`, `list_processes`, `stop_process`.
- [x] Log background stdout/stderr to `/tmp/kennari-proc-<id>.log`, wait 2–3s to catch instant crashes, and extract any detected `http://localhost:<port>` URL.
- [x] **Guardrail:** `run_shell` must NOT auto-background `npm install`, `npm ci`, `pnpm install`, `yarn install`, `pip install`, `cargo build`, or `cargo test`—even inside `&&` chains. Only standalone dev servers (`next dev`, `vite`, `uvicorn`, `python3 -m http.server`, standalone `npm run dev`) or explicit `run_background` calls detach.

### 4. `crates/kennari-daemon`
- [x] `src/config.rs`: Load `OPENROUTER_API_KEY` from env (fallback `~/.hermes/.env`), primary model from `HERMES_LLM_MODEL` (default `deepseek/deepseek-v4.1-flash`), and `fallback_providers` from `~/.hermes/config.yaml` (default `z-ai/glm-5.3-flash`, `minimax/minimax-m3.1-flash`).
- [x] `src/llm.rs`: OpenRouter SSE streaming client; send `"models"` fallback array + client-side failover on HTTP `429`/`500`/`502`/`503`/`504` emitting `DaemonEvent::FallbackNotice`.
- [x] Parse and stream `delta.reasoning`, `delta.reasoning_content`, and `<think>...</think>` as `DaemonEvent::ThinkingDelta`.
- [x] `src/policy.rs`: Score every tool call into the 4 `RiskTier` buckets; default mode is `Autopilot`.
- [x] `src/agent.rs`:
  - `max_steps = 50`.
  - Emit `PlanSummary` at most **once** on step 0 of a user turn.
  - System prompt instructs batching initial discovery into 1–2 tool calls max before writing code.
  - Live `CancelTurn` via `tokio_util::sync::CancellationToken`.
- [x] `src/main.rs`: Bind `/tmp/kennari-daemon.sock` and handle concurrent client connections cleanly.

### 5. Verification Tests
- [x] Unit tests in `policy.rs` for all 4 risk tiers + `Autopilot` vs `Mentor`.
- [x] Unit tests in `supervisor.rs` verifying `npm install && npm run build` stays foreground while standalone `python3 -m http.server 8080` is recognized as a server.
- [x] Unit tests in `config.rs` parsing sample `fallback_providers` YAML.
- [x] `cargo build --workspace && cargo test --workspace` passes cleanly.
