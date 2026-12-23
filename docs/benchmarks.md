# Kennari — Benchmarks

Baselines and measurement method for comparing releases. Each release adds a section. Compare only
like-for-like rows (same host, same command). Anything not measured is marked **n/m** rather than
estimated.

## Host

| Item | Value |
|------|-------|
| CPU / RAM | 2 vCPU, 5,925 MiB RAM |
| OS | Linux 6.8.0-155-generic, headless (no display server, no GPU, `eyes=off`) |
| Toolchain | `rustc 1.100.1 (20ddd0171 2026-11-25)` |

---

## v0.1 baseline — `kennarid` PID 266292

Release build at commit `5f10bf7` ("kennari v0.1: loop guard, UTF-8 safety, stream/turn
watchdogs"), installed 2026-12-19 00:54:36 UTC after the INC-003 fix (see
[incidents.md](incidents.md)). The restart sequence was PID 257603 → 264552 (INC-001/002 fix) →
**266292**.

### Binaries

| Binary | Size (bytes) | sha256 |
|--------|-------------:|--------|
| `~/.local/bin/kennarid` | 8,387,864 | `919b545a5008d15dfbef5728785a7d931bde844a486e7daf500e77ef7128d60f` |
| `~/.local/bin/kennari` | 2,167,656 | `0842a34877811ab0824982d87f6f6225b7fe4ecb75eb80466348c9ce4e9b3ec0` |

### Daemon footprint (idle)

Sampled 2026-12-20 with `ps -o pid,etime,rss,vsz,nlwp,pcpu -p 266292`:

| Metric | Value |
|--------|-------|
| Uptime at sample | 1 d 12 h 26 m (no restart, no panic since start) |
| RSS | 47,312 KiB (~46 MiB) |
| VSZ | 282,460 KiB |
| Threads | 3 |
| CPU (idle) | 0.0 % |
| Socket | `/tmp/kennari-daemon.sock`, answered `process_info` probe at start |

### Test suite

`cargo test --workspace --release`, zero warnings, **159 passed**, 0 failed:

| Crate suite | Tests | Wall time |
|-------------|------:|----------:|
| `kennari-cli` | 48 | 0.02 s |
| `kennari-daemon` | 73 | 2.26 s |
| `kennari-exec` | 24 | 3.62 s |
| `kennari-protocol` | 7 | 0.00 s |
| `kennari-vision` | 7 | 0.00 s |

### Turn behaviour limits (configuration, not measurements)

| Limit | v0.1 value |
|-------|-----------|
| Steps per turn | 50 (`MAX_STEPS`) |
| SSE idle timeout | 60 s, progress-only (`KENNARI_STREAM_TIMEOUT_S`) |
| Model response wall clock | 180 s across failover (`KENNARI_TURN_TIMEOUT_S`) |
| Foreground `run_shell` timeout | 120 s (`KENNARI_SHELL_TIMEOUT_S`) |
| Tool result sent to model | ≤ 8,000 bytes, head 2/5 + tail 3/5 |
| `read_file` | whole file, then the 8,000-byte cut above (no ranges) |
| Context trimming within a turn | none |
| Context window | 128,000 default; 1,048,576 for DeepSeek V4.x / GLM-5.x / MiniMax M3.x |

### Latency

| Metric | Value | Notes |
|--------|-------|-------|
| Cancel → `TurnCancelled` (`sleep 30` / stalled SSE) | ~0.03 s | Measured in a PTY during Phase 5, before this build. Tests assert < 500 ms. |
| Prompt → first token, per-turn tokens, end-to-end task time | **n/m** | No v0.1 task benchmark was recorded. v0.2 must record these for both builds (below). |

---

## Method for v0.2 comparisons

Run each build on the same host with the same model chain:

1. **Footprint:** `ps -o rss,nlwp,pcpu -p $(pgrep -x kennarid)`, idle and after the task set.
2. **Tests:** `cargo build --release --workspace && cargo test --workspace --release`. Record counts,
   warnings and per-suite time.
3. **Task set** (to be fixed in v0.2, at least 3 runs each): (a) read and explain a > 2,000-line
   file, (b) a multi-file edit plus `cargo test`, (c) a long exploration task that hits ≥ 30 steps.
   Record steps, `UsageDetail` prompt/completion tokens per request, peak prompt tokens, wall time,
   guard nudges/stops, and whether trimming fired.
4. Record the PID, commit and binary sha256 next to every result.
