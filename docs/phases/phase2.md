# Phase 2 — Clean Two-Zone TUI (`kennari-cli`)

**Goal:** Build a crisp, flicker-free, Kensei-inspired terminal UI in `crates/kennari-cli` connected to `/tmp/kennari-daemon.sock`, with a compact ASCII scorpion header, live unclipped reasoning, and a collision-free bottom composer.

**Prerequisite:** Phase 1 complete and passing tests.

## Checklist

### 1. Crate Setup
- [x] Add `crates/kennari-cli` to `kennari/Cargo.toml`.
- [x] Connect to `/tmp/kennari-daemon.sock` (auto-start `kennari-daemon` if not running).
- [x] Send current shell working directory (`std::env::current_dir()`) on `StartSession`.

### 2. Zone 1 — Append-Only Stream
- [x] **Startup header (rendered once):**
  - RGB-gradient block-letter `KENNARI` banner (`#A41623` → `#F85E00` → `#FFB563` → `#FFD29D`).
  - Crisp verbatim ASCII scorpion from `/home/hermes/hermes-core/pickthis.txt` (sampled every 2nd row, ~21 rows × ~46 cols, **no** Braille conversion).
  - Single compact telemetry + command bar: `mode · model · branch · cwd` and `/model /usage /mode /skills /diff /sandbox /rules /stop`.
  - No verbose `CORE CAPABILITIES` or multi-line command manuals on startup.
- [x] **Responsive handling:** Hide or compact the scorpion when terminal width `< 65` cols or height `< 30` rows so the `KENNARI` title stays visible.
- [x] **Per-turn stream:**
  - Single `◈ PLAN` block from `PlanSummary` (step 0 only).
  - Live, unclipped `│` left-accented `reasoning` block for the **current step only** (no accumulating previous turns' thoughts, no `... N more lines` truncation).
  - Compact single-line tool indicators (`● READ`, `● WRITE`, `● PATCH`, `● SHELL`, `● BG_SERVER`) with unified diff coloring.
  - Clear `FallbackNotice` line (`↻ fallback → <model>`).
  - Interactive `ThinkTwicePrompt` card (`[y] allow once · [a] allow session · [n] abort`).
  - Clean end-of-turn `Build Summary` showing files changed and key trade-offs.

### 3. Zone 2 — Fixed Borderless Composer
- [x] Dedicated cleared spinner row (`ClearType::CurrentLine`) strictly **above** the horizontal top rule (`────`), showing `((◈ running ... [Esc / Ctrl+C to cancel]))` only while busy.
- [x] Borderless input prompt (`◈ your message here`) with no 4-sided box (avoids resize/scroll artifacts).
- [x] Single muted footer line: `brain: <model> | ctx: <used>/<max> | ✓ ready`.
- [x] `Esc` / `Ctrl+C` sends `CancelTurn` without exiting the CLI; `Ctrl+D` exits cleanly.

### 4. Verification
- [x] Build release binary and install to `~/.local/bin/kennari` (`cp -L --remove-destination`).
- [x] Manual smoke test in both a full-width and half-width terminal pane verifying zero overlapping lines, unclipped reasoning, and working `Esc` cancellation.
