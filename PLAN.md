# Kennari — Architecture & Build Plan

> **Location:** `/home/hermes/hermes-core/kennari/` (standalone Rust workspace; **do not** modify parent `hermes-core` crates or root `Cargo.toml`).

## 1. Vision
Build **Kennari**, an autonomous coding agent that is faster, smoother, and clearer than OpenCode:
- **Autopilot-first:** Executes routine workspace edits, installs, builds, and dev servers end-to-end without nagging for approval.
- **Clear explanations & Mentor guardrails:** Streams concise, readable plans and reasoning; pauses with a **Think-Twice** reflection card only for destructive, external, or desktop-control actions.
- **Hybrid "Brain + Eyes" architecture:** Primary cloud/API coding brain (OpenRouter, inheriting `~/.hermes/config.yaml` fallback providers) paired with a hardware-adaptive local VLM sidecar (Ollama) for free screenshot inspection and opt-in full-PC control.

## 2. Crate Layout
```text
kennari/
├── Cargo.toml                  # Standalone [workspace] (do not add to ../Cargo.toml)
├── PLAN.md
├── docs/
│   ├── v0.2-spec.md            # Next release: read_file range contract + per-turn context trimming
│   ├── benchmarks.md           # Release baselines (v0.1 = kennarid PID 266292) + measurement method
│   ├── incidents.md            # Production bugs: symptom, root cause, fix, regression test
│   ├── design-critique/        # CLI design critiques behind the polish pass
│   └── phases/
│       ├── phase1.md           # Protocol, tools, supervisor, daemon, fallback & policy gate
│       ├── phase2.md           # Two-zone TUI (Kensei-inspired stream + borderless composer)
│       ├── phase3.md           # Hardware probe + local Ollama VLM sidecar + inspect_screen
│       ├── phase4.md           # Opt-in desktop/PC control + Think-Twice enforcement
│       └── phase5.md           # UI/UX overhaul, boxed callouts, slash autocomplete, MCP plugins, cancel fix
└── crates/
    ├── kennari-protocol/       # Shared serde IPC types (NO UI strings, NO ANSI codes)
    ├── kennari-exec/           # Dynamic-cwd tools, background supervisor, later PC control
    ├── kennari-daemon/         # Config loader, OpenRouter failover, risk gate, 50-step agent loop, skills + plugins
    ├── kennari-cli/            # Two-zone append-only TUI + bottom composer
    └── kennari-vision/         # VRAM/RAM probe + Ollama VLM client + screenshot grounding
```

## 3. Build Status

| Phase | Scope | Status |
|-------|-------|--------|
| 1 | Protocol, tools, supervisor, daemon, OpenRouter fallback & policy gate | ✅ Complete — `kennari-protocol` / `kennari-exec` / `kennari-daemon`, 27 tests |
| 2 | Two-zone TUI (`kennari-cli`): banner + ASCII scorpion, live reasoning, borderless composer | ✅ Complete — 12 tests; release binary installed to `~/.local/bin/kennari` |
| 3 | Hardware probe + local Ollama VLM sidecar + `inspect_screen` | ✅ Complete — `kennari-vision` + protocol/exec/daemon/cli wiring, 51 tests |
| 4 | Opt-in desktop/PC control + Think-Twice enforcement | ✅ Complete — `kennari-exec/src/desktop.rs` + protocol/daemon/cli wiring, 55 tests |
| 5 | UI/UX overhaul (2-col home, composer + `/` autocomplete, status bar, boxed callouts), cancel-hang fix, stdio MCP plugins (on top of the earlier polish/skills/plugin-registry pass) | ✅ Complete — `complete.rs` + `ui.rs`/`main.rs` rewrite, `plugins.rs` MCP hub, cancel plumbing in `llm.rs`/`tools.rs`/`agent.rs`, 103 tests |
| Polish / hardening | Compact critique-driven UI, shell timeout, bracketed paste and queue cancellation | ✅ Complete — 8-row welcome box + braille scorpion (+ `--splash`), critique hex palette, grouped tool rows, right-aligned `YOU` bubbles, `vision` rename, `run_shell` 120s timeout (`KENNARI_SHELL_TIMEOUT_S`) with group kill + detached-server hint, bracketed paste, cancel-clears-queue; 126 tests, zero warnings; release binaries reinstalled and `kennarid` restarted |
| Reliability guardrails | Deterministic loop/progress guard (`kennari-daemon/src/guard.rs`): identical-call note → block → clean stop, near-identical shell paging nudge, exploration-streak nudge (8 steps) / stop (15), failure-streak nudge; explained stop on 50-step budget; UTF-8-safe head+tail tool-output truncation; malformed tool args rejected instead of run as `{}`; unique ids for id-less tool calls | ✅ Complete — 141 tests, zero warnings (binaries reinstalled with the stall fix below) |
| Stream-stall fix | Root cause of the 27-min `thinking` hang on `deepseek-v4.1-flash`: `ThinkSplitter::held_suffix` sliced mid-UTF-8 (`—`) and panicked the turn task before its terminator. Fixed, plus defence in depth in `kennari-daemon`: idle watchdog now counts only real progress (content / reasoning / tool-call deltas, usage), not SSE keep-alive comments (`KENNARI_STREAM_TIMEOUT_S`, 60s, fails over); new wall-clock limit per model response across failover (`KENNARI_TURN_TIMEOUT_S`, 180s, terminal); `data: [DONE]` now ends the read even if the socket stays open; deterministic `TurnEnd` → at most one `Error` + exactly one terminator for every exit (done / cancel / guard stop / budget / LLM failure); `supervise_turn` turns a panic into `Error` + `TurnComplete` and aborts a cancelled turn still wedged after 3s; one live turn per session (a new `SendTurn` cancels the old one), turns cancelled on client disconnect, stale approvals pruned | ✅ Complete — 158 tests, zero warnings; binaries reinstalled, `kennarid` restarted |
| Supervisor UTF-8 fix | `kennari-exec/src/supervisor.rs` `detect_url` panicked on multibyte dev-server output (`—`); now compares raw bytes, `tail()` starts on a whole character, `multibyte_utf8_output_never_panics` regression test; workspace-wide sweep of raw `&str` slicing found nothing else unsafe ([incidents.md](docs/incidents.md) INC-001…003) | ✅ Complete — 159 tests, zero warnings; `kennarid` PID 266292 = **v0.1 baseline** ([benchmarks.md](docs/benchmarks.md)); included in commit `5f10bf7` |
| v0.2 | Ranged `read_file` (`offset`/`limit`, numbered lines, 16 KiB line-aligned cap, exempt from the 8 KB head+tail cut) and deterministic per-turn context trimming (`context.rs`: 80 % trigger → 60 % target, protected system/prompt/last 3 steps, tiered stubs, clean stop when exhausted). `ui.rs`/CLI styling stay frozen | ✅ Implemented — [docs/v0.2-spec.md](docs/v0.2-spec.md) §1 + §2 (budget cap `KENNARI_TURN_CTX_BUDGET`, default 160k tokens); 187 tests, zero warnings; binaries reinstalled, `kennarid` PID 315134. Still open: v0.2 benchmark run (§3) |
| v0.3 | **Scoped reads:** `read_file` accepts relative (incl. `..`) and absolute paths, canonicalized, inside the session cwd or `KENNARI_EXTRA_READ_ROOTS` (colon-separated absolute dirs, read from `kennarid`'s environment); `offset`/`limit` and the 16 KiB cap unchanged; `write_file`/`patch_file` stay in the cwd and now also refuse symlinks that leave it. **Trim tier 5** (`context.rs`): skill/plugin output compacts to a header + one-line summary (skill sections / start of the plugin result) after act output; failures and narration are now tiers 6–7. **UI:** SSE deltas coalesced in batches ≤ 256 with a ~30 fps repaint cap (100 ms tick when quiet, input polled every ≤ 30 ms), `+`/`-` diff (≤ 12 rows) per `patch_file`, status bar shows cwd + ctx % + elapsed (model name and hotkey hint shrink first) | ✅ Complete — 197 tests, zero warnings; verified in a PTY against a mock model (20,000 deltas → 20 repaints, cancel 115 ms mid-flood); binaries reinstalled, `kennarid` PID 319516 |
| TUI restyle | CLI only (`ui.rs`, `main.rs`): palette Wine Plum `#582630`, Dusty Mauve `#A54657`, Sandy Brown `#F1A66A`, Vibrant Coral `#F26157`, Banana Cream `#F7EE7F` plus neutral cream/gray text; half-block scorpion drawn from one pixel grid (20×6 on the home card at ≥ 60 cols, 40×12 for `--splash`), replacing the Braille art; all borders go through `Frame` (idle / default / active / alert / error) with rounded corners, incl. open panels for answers, `patch_file` diffs and failed or guard-blocked calls; the composer rule shows the turn state | ✅ Complete — 200 tests, zero warnings; checked in a PTY at 120/80/50 cols; `kennari` reinstalled, `kennarid` binary unchanged (no restart) |

**Phase 1 highlights:** `/tmp/kennari-daemon.sock` daemon with dynamic-`cwd` tools, a process
supervisor (`is_background_command` guardrail), OpenRouter SSE streaming with client-side model
failover, a 4-tier Risk Gate defaulting to `Autopilot`, and a 50-step agent loop with live
`CancelTurn`.

**Phase 2 highlights:** the `kennari` binary in `crates/kennari-cli` — a gradient block-letter
`KENNARI` banner plus the verbatim ASCII scorpion crest (hidden when the pane is `< 65` cols or
`< 30` rows), a fixed borderless dock (dedicated cleared spinner row → top rule → `◈` composer →
one-line footer), and per-turn stream items (`◈ PLAN`, unclipped `│` reasoning, tool indicators,
fallback notice, Think-Twice card, build summary). The CLI auto-starts `kennarid` (detached via
`setsid`) when the socket is absent. Live `ThinkingDelta` streaming verified end-to-end against
OpenRouter. Verify with `cargo build --release --workspace && cargo test --workspace`.

**Phase 3 highlights:** `kennari-vision` — a non-blocking "Eyes" sidecar. `probe` detects the GPU and
VRAM (`nvidia-smi`, AMD sysfs `mem_info_vram_total`, Apple `sysctl` unified memory, `sysinfo` RAM)
and maps it to an Ollama VLM tier (`< 4 GB` → `qwen3-vl:2b`, `4–7 GB` → `qwen3-vl:4b`, `8–15 GB` →
`qwen3-vl:8b`, `16 GB+` → `qwen3-vl:32b`); the daemon emits `HardwareProfile` on session start and
the CLI renders `eyes:` in the footer with `/hardware`, `/vision <model>`, and `/vision off`. The
`client` checks Ollama reachability/model presence and returns a clear setup hint (never blocking
text-only coding) plus a base64 screenshot → compact JSON observation
(`visible_text`/`layout_issues`/`interactive_elements`). `inspect_screen(target, prompt)` in
`kennari-exec` captures a URL (or reads an image) via headless Chromium when present and is wired
into the brain loop as the Eyes half of Brain→Eyes→Brain. On a headless host (no GPU/Ollama) the
daemon reports `backend=cpu`, `eyes=off` + install hint and coding continues normally.

**Phase 2 carryover:** `DaemonEvent::UsageUpdate { used, max }` is emitted by the daemon after each
OpenRouter response (parsed from the streamed `usage` chunk, `max` = `KENNARI_CTX_MAX`, default
128000), and the CLI footer now shows real `ctx: <used>/<max>` counts instead of `0/0`.

**Phase 4 highlights:** opt-in full-PC control, **default off**. `kennari-exec/src/desktop.rs`
auto-detects the display server (`classify` → X11 / Wayland / Headless) and drives guarded input via
`xdotool` (X11) or `ydotool`/`wtype` (Wayland) plus screenshots via `maim`/`scrot`/`import` or
`grim`/`gnome-screenshot`; every action is timeout-bounded and returns a clean `headless` error when
no display exists. `DaemonEvent::PcControlUpdate` + `ClientCmd::SetPcControl` arm/disarm per session
(`/pc-control on|off`, footer `⚡ pc: ARMED`). Desktop tools (`desktop_screenshot`, `mouse_click`,
`mouse_move`, `keyboard_type`, `key_press`, `app_launch`) are **default-denied** in both the agent and
`kennari-exec` while disarmed, and scored `RiskTier::ThinkTwice` (80–95) when armed, so each one
emits a `ThinkTwicePrompt` (exact coordinates/target, reason, impact outside the workspace) before
execution; `Esc`/`Ctrl+C` abort instantly via `CancelTurn`/`Abort`. Live verification on this
headless host: default off → arm → `mouse_click` prompted at `think_twice` 85 `(5,5)` → approved →
clean headless error; disarmed → refused with no prompt. The only Phase-4 item left unchecked is the
on-desktop browser/vision click-through, which needs a real display server.

**Phase 5 (first pass) — polish / skills / plugin registry highlights:** five live-testing fixes — `TurnComplete.steps` now reports
the iterations actually taken (`StepTracker`, not `MAX_STEPS`), every tool (incl. `inspect_screen` →
`● VISION`, `list_processes` → `● PS`, `stop_process` → `● STOP`, and all desktop tools) has an
explicit indicator label so none renders as a blank `● TOOL `, `◈ PLAN` emits only the concise
goal (`plan_summary`, never the system prompt), `SessionReady` carries the resolved primary model id
so the startup bar/footer show e.g. `deepseek/deepseek-v4.1-flash` instead of `(default)`, and the
final answer renders without the `│` reasoning gutter with lightweight `**bold**`/`` `code` ``
styling. **Progressive-disclosure skills** (`kennari-daemon/src/skills.rs`): scans
`<cwd>/.kennari/skills/*`, `~/.kennari/skills/*`, and the read-only `~/.hermes/skills/*` bridge for
`SKILL.md` (YAML frontmatter `name`/`description`/`tags`); only the compact index is injected into
the system prompt and the agent loads full instructions on demand via the daemon-owned `load_skill`
tool (emitting `SkillLoaded` → `◈ SKILL · <name>`). CLI: `/skills` (compact list),
`/skill <name>` (pin for the next turn), `/skills on|off <name>`; startup shows only `skills: <N>`.
**Plugin registry** (`kennari-daemon/src/plugins.rs`): optional `~/.kennari/plugins.json` (list or
`{plugins:[…]}`) of external stdio tools; missing/malformed → empty registry, never blocks startup.
CLI: `/plugins` shows `active`/`disabled`/`error`.

**Phase 5 (UI/UX overhaul) highlights:**
- **Cancel fix.** Every await in a turn races the `CancellationToken`: the OpenRouter request, the SSE
  read (`llm::Cancelled`), `run_shell` (own process group; `SIGTERM` → 250 ms → `SIGKILL` of the whole
  group, `kill_on_drop` as a backstop), every other tool (`execute_tool_cancellable`), MCP `tools/call`,
  and the Think-Twice approval wait. A cancelled (or approval-aborted) turn ends with the new
  `DaemonEvent::TurnCancelled { steps, duration_ms }` **instead of** `TurnComplete`. Tests: `sleep 30`
  and a stalled mock SSE stream are aborted in `< 500 ms` (measured ~0.03 s in a PTY). `kennari-cli`
  arms a 2 s safety timer after `CancelTurn`; on expiry it forces the UI idle with a boxed
  `⚠ TURN CANCELLED (FORCED)` notice and discards the late terminator. Raw mode is restored by a `Drop`
  guard, a panic hook, and a SIGTERM/SIGHUP handler.
- **Home screen.** Container `min(term − 4, 96)`, centered, drawn as one rounded accent box. Wide (box ≥ 90 cols and ≥ 32 rows): left =
  gradient `KENNARI` title above the verbatim `pickthis.txt` scorpion (every 2nd row of its ink bounding
  box, 53×22, pure ASCII — no Braille), right = session info (`mode`, `model`, `branch`, `cwd`, `eyes`
  tier, `skills`, `plugins · MCP tools`), tagline and quick commands beside the scorpion. 76–89 cols:
  title | info on top, scorpion centered beneath. `< 76` cols: single column, crest hidden.
- **Composer / status bar.** Full-width top rule, `› ` prompt with a muted placeholder that vanishes on
  typing, horizontally scrolling input, spinner row strictly above the rule
  (`((◈ editing notes.py · 4.2s · Esc to cancel))`), and a one-line status bar
  `model · cwd · used/max [bar] pct · ↑ t/s · elapsed · vision · ✓ ready` that degrades field-by-field
  (vision → tok/s → context bar → model name → cwd → elapsed) and never wraps. `⚡ pc: ARMED` is kept at any width.
  Context max is the real window (`1_048_576` for DeepSeek V4.x / GLM-5.x / MiniMax M3.x, else 128k),
  overridable with `KENNARI_CTX_MAX`; the daemon sends it right after `SessionReady`.
- **`/` autocomplete** (`complete.rs`): live popup under the composer filtering all commands (prefix
  first, then substring), `/skill <partial>` completes discovered skill names, `/mode`, `/pc-control`
  and `/vision` complete their arguments; `Up`/`Down` (wrapping), `Tab` fills, `Enter` runs (or fills
  when an argument is still needed), `Esc` dismisses. Typos like `/skils` now error instead of being
  sent to the model; `/etc/hosts …` style prompts still go to the agent.
- **Callouts.** `╭─ HEADLINE ─╮` boxes (exactly `min(term,100)` wide) for Mentor guidance (cyan; in
  Mentor mode narration that precedes a tool call), Think-Twice (amber, red at risk ≥ 85), Task
  Complete (green: outcome, modified files, served `localhost` URLs), Task Failed (red: exact error +
  hint), Turn Cancelled (yellow), `/usage`, `/plugins`, `/skills`, `/help`, `/diff`. Thinking streams as a
  rolling 8-row tail in readable warm gray and collapses to `▸ thinking · N lines · /think to expand`;
  `/think` toggles full expansion. Final prose has no `│` gutter and renders headings, bullets, fenced
  code, `**bold**`, `` `code` ``. `/skills` truncates descriptions to 70 chars; `/skill <name> --info`
  shows the rest.
- **MCP plugins** (`plugins.rs`): `~/.kennari/plugins.json` entries (`name`, `command`, `args`, `env`,
  `cwd`, `enabled` — default off) are spawned as stdio MCP servers (`initialize` →
  `notifications/initialized` → paginated `tools/list`) concurrently **in the background** with a
  per-plugin timeout (`KENNARI_MCP_TIMEOUT_MS`, default 5 s), so a broken plugin never delays the
  socket. Tools are advertised as `mcp__<plugin>__<tool>`, scored `External` (55) by the Risk Gate and
  invoked with `tools/call`. `/plugins` sends `ListPlugins` and shows live status
  (`connected · N tools`, `connecting…`, `disabled`, `error` + reason; a server that later dies reads
  `error`). Verified live: a mock server connected with 2 tools while a hung server and a missing binary
  reported `error` within the timeout.
- **Follow-up:** the composer stays editable mid-turn (Enter queues the next prompt; Esc/Ctrl+C still
  cancel), `Ctrl+T` toggles thinking, and `llm.rs` enforces an SSE idle timeout
  (`KENNARI_STREAM_TIMEOUT_S`, default 60 s) that fails over to the next model.

