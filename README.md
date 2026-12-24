# kennari

`kennari` is a terminal UI for a coding agent; it talks to `kennarid`, a daemon that listens on the Unix socket `/tmp/kennari-daemon.sock`, runs the agent loop and tools, and streams model responses from OpenRouter.

## Install

Both binaries go into `~/.local/bin`, which must be on your `PATH`.

### Prebuilt (Linux x86_64)

```sh
mkdir -p ~/.local/bin
curl -fL https://github.com/Lamberto673/self-educating-agent/releases/download/v0.3/kennari-v0.3-linux-x86_64.tar.gz -o /tmp/kennari.tar.gz &&
  tar -xzf /tmp/kennari.tar.gz -C ~/.local/bin
```

### From source

Requires Rust 1.91 or newer and a C compiler.

```sh
git clone https://github.com/Lamberto673/self-educating-agent.git
cd self-educating-agent
cargo build --release --workspace
mkdir -p ~/.local/bin
install -m755 target/release/kennari target/release/kennarid ~/.local/bin/
```

## Quick start

Start the daemon:

```sh
export OPENROUTER_API_KEY=<your key>
setsid kennarid </dev/null >/tmp/kennarid.log 2>&1 &
```

Open a project:

```sh
cd /path/to/project
kennari
```

The directory you start `kennari` in is the session's working directory. An optional argument sets the mode: `kennari autopilot` (default), `kennari copilot` or `kennari mentor`.

If no daemon is running, `kennari` starts one with its own environment. To apply changed settings, stop the daemon with `pkill -x kennarid` and start it again.

## Configuration

These variables are read by `kennarid`, so they must be set in the daemon's environment. Setting them for `kennari` has no effect on a daemon that is already running. The daemon also loads variables it does not already have from `~/.hermes/.env`.

| Variable | Default | Purpose |
|---|---|---|
| `OPENROUTER_API_KEY` | none | OpenRouter API key |
| `KENNARI_EXTRA_READ_ROOTS` | none | Colon-separated absolute directories that `read_file` may read in addition to the working directory |
| `KENNARI_TURN_CTX_BUDGET` | `160000` | Maximum prompt tokens per turn; the smallest context window in the model chain, minus a 16,384-token reserve, also applies |
| `KENNARI_STREAM_TIMEOUT_S` | `60` | Seconds without stream progress before switching to the next model |
| `KENNARI_TURN_TIMEOUT_S` | `180` | Seconds allowed for one complete model response, including failover; the turn ends when it is exceeded |

## Safety and context

- **Ranged reads:** `read_file` takes `offset` (first line, 1-based) and `limit` (default 400 lines, maximum 2,000) and returns at most 16 KiB of numbered lines.
- **Read scope:** `read_file` accepts relative and absolute paths. The resolved path must be inside the working directory or a `KENNARI_EXTRA_READ_ROOTS` directory.
- **Write scope:** `write_file` and `patch_file` accept only relative paths inside the working directory and refuse symlinks that lead out of it.
- **Shell commands are not sandboxed:** `run_shell` starts in the working directory but has your user's permissions. Commands matching known destructive patterns, such as `rm -rf`, `sudo` and `git reset --hard`, need approval in every mode; `copilot` and `mentor` ask for more.
- **Context trimming:** when a turn's prompt exceeds 80% of its budget, older tool output is replaced with short stubs until it is at 60%. The rules are deterministic. The system prompt, your prompt and the last 3 steps are kept; skill and plugin output has its own tier and is reduced to a one-line summary. If that is not enough, the turn stops with an error.
- **Watchdogs:** stalled streams and slow responses are cut off by the two timeouts above.
- **Loop guard:** repeated identical calls are flagged, then blocked. A turn stops after repeated warnings, 15 consecutive exploration-only steps, or 50 steps in total.

## Controls

| Input | Action |
|---|---|
| `Enter` | Send the prompt, or queue it while a turn is running |
| `Esc` or `Ctrl+C` | Cancel the running turn; clear the input when idle |
| `Ctrl+T` | Expand or collapse thinking |
| `Ctrl+D` | Quit when idle |
| `/` | List commands with autocomplete |

Common commands: `/help`, `/mode`, `/usage`, `/diff`, `/skills`, `/plugins`, `/stop`, `/quit`.

## Tests

```sh
cargo test --workspace
```
