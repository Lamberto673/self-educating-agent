Implement **Phase 5 — UI/UX Overhaul (Hermes / OpenCode Feel), Boxed Callouts, Slash Autocomplete, MCP Plugins & Cancel Fix** inside `/home/hermes/hermes-core/kennari/` (do NOT modify parent `hermes-core` crates or `../Cargo.toml`).

Use proper Rust TUI/formatting crates where helpful (`crossterm`, `unicode-width`, `textwrap`, and clean Unicode box-drawing `╭─╮│╰─╯`) so alignment, wrapping, and colors are pixel-accurate across terminal widths.

---

### 1. Fix the `cancelling ...` Hang & Freeze (`kennari-daemon` + `kennari-cli`)
- Wrap **every** awaiting operation in the agent turn loop (`llm.rs` SSE read/retry loop, `tools.rs` `run_shell`, and `ThinkTwice` approval wait) inside `tokio::select!` with `cancel_token.cancelled()` so `Esc` / `Ctrl+C` aborts immediately instead of hanging on OpenRouter or a child process.
- Kill any active foreground child process group on cancel (`SIGTERM` → `SIGKILL`).
- Emit an explicit `DaemonEvent::TurnCancelled { steps, duration_ms }` immediately upon cancellation so `kennari-cli` resets the spinner and footer back to `✓ ready` in `< 200ms`.
- In `kennari-cli`, add a 2-second safety timeout after sending `CancelTurn` that forces the UI back to idle with a boxed `⚠ TURN CANCELLED (FORCED)` notice if the daemon doesn't respond, and always restore terminal raw mode cleanly on exit/panic.

---

### 2. Two-Column Balanced Home UI (`kennari-cli/src/ui.rs`)
- Redesign the startup screen into a **clean 2-column layout (rows & columns)** inside a **compact, balanced container width** (e.g., `max_width = min(term_width - 4, 96)` — NOT stretched full-width across ultrawide terminals, and gracefully stacking/hiding the crest on narrow terminals `< 76` cols):
  - **Left Column:** The RGB-gradient block-letter `KENNARI` title stacked directly above the **full-detail verbatim ASCII scorpion** from `/home/hermes/hermes-core/pickthis.txt` (do NOT lose scorpion detail or convert to Braille).
  - **Right Column:** Vertically aligned beside the scorpion:
    - Session info (`mode`, `model`, `branch`, `cwd`, `eyes` hardware tier, `skills` count, `plugins/MCP` count).
    - Short tagline & key capabilities (Autopilot-first, Mentor safety, local Eyes).
    - Compact quick-command cheatsheet (`/mode`, `/skills`, `/plugins`, `/usage`, `/hardware`, `/vision`, `/pc-control`, `/think`, `/stop`).

---

### 3. Full-Width Input Bar, Live `/` Search Autocomplete & Hermes-Style Status Bar
- **Full-Width Borderless Composer:** Top horizontal rule (`────`) spanning the **full terminal width**, `› ` prompt with muted placeholder text (`Ask Kennari to build, edit, or inspect...`) that disappears when typing.
- **Google-Search-Style `/` Autocomplete Popup:**
  - The moment the user types `/` in the input bar, render a live, filterable suggestion list directly above (or below) the input line matching all slash commands (`/mode`, `/model`, `/usage`, `/skills`, `/skill`, `/plugins`, `/hardware`, `/vision`, `/pc-control`, `/think`, `/diff`, `/stop`, `/help`) plus discovered skill names when typing `/skill `.
  - Highlight the active match, show a 1-line description beside each command, and support `Up` / `Down` to navigate, `Tab` to autocomplete, `Enter` to run, and `Esc` to dismiss.
- **Rich Single-Line Bottom Status Bar** (full width, gracefully dropping trailing fields on narrow terminals so it never wraps):
  - Format: `deepseek-v4.1-flash · 7.5k/1.0M [██░░░░░░] 1% · ↑ 142 t/s · 14.2s · eyes: off · ✓ ready`
  - Show `⚡ pc: ARMED` in amber/red only when PC control is enabled.
  - Read real model context max (e.g., `1_048_576` for DeepSeek V4.1 Flash / GLM-5.3 / MiniMax, configurable via `KENNARI_CTX_MAX`).
- **Live Spinner Row:** Strictly above the composer rule, showing elapsed time and current action (`((◈ editing notes.py · 4.2s · Esc to cancel))`).

---

### 4. Visual Hierarchy: Boxed Callouts, Readable Thinking & Status Cards
- **Highlighted Box Containment (`╭─ HEADLINE ───╮ ... ╰──────────────╯`):**
  - **Important Info / Alerts / Mentor Mode Guidance:** Render inside a highlighted amber/cyan bordered box with a bold headline (e.g., `╭─ ◈ MENTOR · ARCHITECTURE & RISK ─╮`) so key explanations, trade-offs, and warnings pop immediately.
  - **Think-Twice Prompt:** Crisp high-contrast amber/red bordered box (`╭─ ⚠ THINK TWICE · risk 85/100 ─╮`) with action, impact, and `[y] allow once · [a] allow session · [n] abort`.
  - **Job Finished / Failed / Cancelled Summary Cards:**
    - Success: Green-bordered box (`╭─ ✓ TASK COMPLETE · 6 steps · 14.2s ─╮`) listing modified files, background services/URLs, and key outcome.
    - Failure: Red-bordered box (`╭─ ✕ TASK FAILED ─╮`) with the exact error and next-step hint.
    - Cancelled: Yellow-bordered box (`╭─ ⚠ TURN CANCELLED · 3 steps ─╮`).
- **Chain of Thought / AI Thinking (`ThinkingDelta`):**
  - Keep it **clearly readable** (soft warm gray/slate, NOT barely visible) with a clean `│` left accent.
  - Show a compact rolling window (last `8` lines) while streaming so it doesn't flood the screen, collapsing to `▸ thinking · 42 lines · /think to expand` once the step finishes. `/think` toggles full expanded thinking on/off.
- **Final Assistant Prose (`AssistantDelta`):** No `│` gutter; render clean ANSI formatting for headings, `**bold**`, inline `` `code` ``, bullet lists, and fenced code blocks.
- **Compact `/skills` & Rich `/usage`:**
  - `/skills` truncates each description to **1 line** (`~70` chars) with `...`; `/skill <name> --info` shows the full text.
  - `/usage` renders a clean boxed Hermes-style usage table (input/output/reasoning tokens, API calls, context % bar, avg `tok/s`).

---

### 5. Real MCP / Stdio Plugin Support (`kennari-daemon/src/plugins.rs`)
- Upgrade `~/.kennari/plugins.json` from a passive registry to working **stdio MCP / JSON-RPC tool discovery**:
  - Support spawning enabled stdio MCP servers (`initialize` + `tools/list` + `tools/call`) with strict timeouts so a broken plugin never blocks startup.
  - Expose discovered plugin tools to the agent loop routed through the existing 4-tier **Risk Gate** (`External` by default).
  - `/plugins` displays each plugin's live status (`connected · N tools`, `disabled`, or `error`) inside a clean box.

---

### 6. Mandatory End-to-End Verification (Test Everything Yourself Before Stopping)
1. **Unit & Integration Tests:**
   - `CancelTurn` cancels a sleeping `run_shell` (`sleep 30`) and a stalled mock SSE stream in `< 500ms` and emits `TurnCancelled`.
   - Status bar, 2-column home UI, and boxed summary cards render cleanly at `120`, `80`, and `50` column widths without wrapping or overlapping.
   - Slash `/` autocomplete filtering and selection logic.
   - Mock stdio MCP plugin discovery + tool invocation test.
2. **Live Daemon & PTY Verification:**
   - Run `cargo build --release --workspace && cargo test --workspace` (zero warnings, all tests passing).
   - Reinstall `~/.local/bin/kennari` and `~/.local/bin/kennarid`, restart `kennarid`, and run a **real scripted PTY + socket test** verifying:
     - 2-column home UI renders cleanly with the full scorpion on the left and info on the right.
     - A real coding turn completes with a green boxed `TASK COMPLETE` summary.
     - Sending `CancelTurn` mid-turn returns to `✓ ready` cleanly without freezing.
3. Check off all items in `docs/phases/phase5-ui-ux.md`, update `PLAN.md`, and stop.

---

## Completion checklist (Phase 5)

### 1. Cancel hang & freeze
- [x] `llm.rs`: request send, error-body read and SSE read race `cancel.cancelled()` (`Cancelled` error)
- [x] `tools.rs` `run_shell`: own process group, `SIGTERM` → `SIGKILL` on cancel; other tools abandoned via `execute_tool_cancellable`
- [x] Think-Twice approval wait races cancel; an aborted approval ends the turn as cancelled
- [x] `DaemonEvent::TurnCancelled { steps, duration_ms }` emitted immediately (replaces `TurnComplete` for cancelled turns)
- [x] `kennari-cli`: 2 s safety timeout → boxed `⚠ TURN CANCELLED (FORCED)`; raw mode restored on exit / panic / SIGTERM / SIGHUP

### 2. Two-column home
- [x] Container `min(term − 4, 96)`, collapses `< 76` cols
- [x] Left: gradient `KENNARI` + verbatim `pickthis.txt` scorpion (no Braille); right: mode/model/branch/cwd/eyes/skills/plugins + quick commands
- Note: the scorpion is drawn at the existing 53×22 size (every 2nd source row, to correct the terminal's 2:1 cell aspect), so the side-by-side layout needs a box ≥ 90 cols (≥ 94-col terminal); 76–93 cols stack the scorpion under a title | info row.

### 3. Composer, autocomplete, status bar
- [x] Full-width top rule, muted placeholder that disappears on typing
- [x] Live `/` popup: `/skill ` skill names, `Up`/`Down`, `Tab`, `Enter`, `Esc`
- [x] Spinner row strictly above the rule with elapsed time + action
- [x] Single-line status bar that drops trailing fields; `⚡ pc: ARMED`; real context max (`KENNARI_CTX_MAX`)

### 4. Callouts & hierarchy
- [x] Boxes: Mentor, Think-Twice, Task Complete (green), Task Failed (red), Turn Cancelled (yellow)
- [x] Rolling 8-line thinking tail, collapsible, `/think` toggle
- [x] Gutter-free styled final prose (headings, bullets, code fences, bold, inline code)
- [x] `/skills` 1-line descriptions (~70 chars) + `/skill <name> --info`; boxed `/usage`

### 5. MCP plugins
- [x] stdio `initialize` / `tools/list` / `tools/call` with strict timeouts; never blocks startup
- [x] Discovered tools go through the Risk Gate (`External`)
- [x] `/plugins` shows live `connected · N tools` / `disabled` / `error` in a box

### 6. Verification
- [x] Tests: `CancelTurn` vs `sleep 30` and vs a stalled mock SSE stream (`< 500 ms`, `TurnCancelled`); home / status bar / cards / popup at 120, 80, 50 cols with no wrapping; `/` filtering + key handling; mock stdio MCP discovery, call, cancel, and broken-plugin timeouts
- [x] `cargo build --release --workspace && cargo test --workspace` — zero warnings, 103 tests pass
- [x] `~/.local/bin/kennari` + `kennarid` reinstalled, `kennarid` restarted
- [x] Scripted PTY + socket run: 2-column home with the scorpion beside the info; real turn → green `TASK COMPLETE`; mid-turn Esc against a mock `sleep 30` → yellow `TURN CANCELLED` in ~30 ms, back to `✓ ready`, no leftover process; stopped daemon → forced reset after 2.0 s; live MCP socket test

## Follow-up pass (UI/UX polish)
- [x] Home UI enclosed in one rounded accent box; row widths measured with `unicode-width` (ANSI stripped) and asserted identical at 120/90/80/50 cols
- [x] Composer stays live while a turn runs (typing, editing keys, `/` popup); `Enter` queues the prompt (`⏎ queued next: …` row above the spinner) and it auto-runs after `TurnComplete`/`TurnCancelled`; `Esc` / `Ctrl+C` (and `/stop`) still cancel at once, 2 s forced-reset kept
- [x] `Ctrl+T` toggles expanded thinking (idle and busy), same state as `/think`; collapsed marker reads `Ctrl+T or /think to expand`; spinner hints `Ctrl+T thinking` while thinking streams
- [x] `kennari-daemon/llm.rs`: SSE idle timeout (`KENNARI_STREAM_TIMEOUT_S`, default 60) on the response headers and on every chunk read; a stall fails over to the next model (`FallbackNotice` reason `stream stalled`) or ends with a clean `stream stalled: no data for Ns` error. Text already streamed from the stalled model stays on screen, so a failover can repeat some of it.

