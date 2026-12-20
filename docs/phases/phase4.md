# Phase 4 — Opt-In Full-PC Control

**Goal:** Enable Kennari to interact with desktop windows, mouse, and keyboard **only** when explicitly granted by the user, gated behind the `ThinkTwice` policy tier.

**Prerequisite:** Phase 3 complete (`kennari-vision` providing UI element coordinates).

## Checklist

### 1. Permission Toggle (Disabled by Default)
- [x] Add session-scoped `pc_control_enabled: bool` (defaults to `false`).
- [x] Add `/pc-control on` and `/pc-control off` commands in `kennari-cli`.
- [x] Visually indicate when PC control is armed in the status footer (e.g., `pc: ARMED`).

### 2. Desktop Driver (`crates/kennari-exec/src/desktop.rs`)
- [x] Desktop screenshot capture (Wayland/X11 auto-detect on Linux, fallback message if headless VM has no display).
- [x] Guarded input actions: `mouse_click(x, y)`, `mouse_move(x, y)`, `keyboard_type(text)`, `key_press(combo)`, `app_launch(cmd)`.
- [x] Return clear errors when running on a headless server without a display rather than hanging.

### 3. `ThinkTwice` Policy Enforcement
- [x] Score all desktop input actions at risk `80–95` (`RiskTier::ThinkTwice`).
- [x] Before every unapproved desktop action, emit `ThinkTwicePrompt` showing exact coordinates/target, reason, and impact outside the workspace.
- [x] Support instant abort via `Esc` / `Ctrl+C` (emergency stop).

### 4. Verification
- [x] Unit tests confirming desktop actions are blocked when `pc_control_enabled == false` and scored as `ThinkTwice` when enabled.
- [ ] Live end-to-end test on a desktop session (opening a browser, verifying UI via `kennari-vision`, clicking a button after approving the prompt). _Blocked on this headless VM (no DISPLAY/WAYLAND_DISPLAY); the arm→ThinkTwice→approve→execute control path is verified live instead, ending in the clean headless error._
