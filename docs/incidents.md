# Kennari — Incident Log

One entry per production-affecting bug: what the operator saw, the root cause, the fix, and how
regressions are caught. Newest last. Times are UTC. The `kennarid` log is `/tmp/kennarid.log`. It does
not survive every restart (it was empty on 2026-12-20), so copy panic lines into the entry before
restarting the daemon.

| ID | Date | Component | Summary | Fixed in |
|----|------|-----------|---------|----------|
| [INC-001](#inc-001--llmrs-utf-8-slice-panic-in-thinksplitter) | 2026-12-17 → 2026-12-19 | `kennari-daemon/src/llm.rs` | UTF-8 slice panic in `ThinkSplitter::held_suffix` killed the turn task | v0.1 (`5f10bf7`) |
| [INC-002](#inc-002--turn-stuck-in-thinking-for-27-minutes) | 2026-12-19 | `kennari-daemon` turn lifecycle | Turn stayed in `thinking` for 27+ min after drafting output | v0.1 (`5f10bf7`) |
| [INC-003](#inc-003--supervisorrs-utf-8-slice-panic-in-detect_url) | 2026-12-19 | `kennari-exec/src/supervisor.rs` | UTF-8 slice panic in `detect_url` on dev-server output | v0.1 (`5f10bf7`) |

---

## INC-001 — `llm.rs` UTF-8 slice panic in `ThinkSplitter`

- **Severity:** high: the turn task died silently, causing INC-002.
- **First seen:** 2026-12-17 05:44 (`/tmp/kennarid4.log`), again in the 2026-12-18/19 daemon
  (PID 257603) log while serving `deepseek/deepseek-v4.1-flash`.
- **Fixed:** 2026-12-19 ~00:32. `kennarid` restarted as PID 264552.

**Symptom.** No error was shown in the UI. The log had:

```text
thread 'tokio-rt-worker' (191989) panicked at crates/kennari-daemon/src/llm.rs:100:32:
start byte index 6 is not a char boundary; it is inside '—' (bytes 5..8 of string)

thread 'tokio-rt-worker' (257606) panicked at crates/kennari-daemon/src/llm.rs:145:32:
start byte index 39 is not a char boundary; it is inside '—' (bytes 37..40 of string)
```

**Root cause.** `ThinkSplitter` splits streamed text into reasoning and answer at `<think>` /
`</think>` tags that can arrive split across SSE chunks. `held_suffix(buf, tag)` checked each
trailing length `l` by slicing `&buf[buf.len() - l..]`, a raw byte index. When a chunk ended in a
multibyte character (`—` is 3 bytes, and DeepSeek emits it often), the slice began inside the
character and panicked. Because the panic happened inside the spawned turn task, nothing sent a
terminator event.

**Fix.** `held_suffix` only considers starts where `buf.is_char_boundary(start)` holds, and the
emitted prefix always ends on a character boundary (`llm.rs`, see the doc comment at "Only cuts on
UTF-8 character boundaries"). Regression test
`llm::tests::think_splitter_survives_multibyte_chunk_edges` feeds chunks that end in `—`, split a
tag next to multibyte text (`深い—考え`, `…`, `é`), and checks `held_suffix` directly.

**Follow-ups.**
- Workspace sweep for raw byte slicing on arbitrary text: done in INC-003.
- Make sure a task panic can never hang the UI: done in INC-002 (`supervise_turn`).

---

## INC-002 — Turn stuck in `thinking` for 27 minutes

- **Severity:** high: the UI showed a live spinner indefinitely, and only a client restart recovered.
- **Reported:** 2026-12-19 ~00:07 on `deepseek/deepseek-v4.1-flash`. The daemon (PID 257603) had been
  up since 2026-12-18 10:58.
- **Fixed:** 2026-12-19 ~00:32, PID 264552. 158 tests at the time.

**Symptom.** The model had visibly drafted its answer, but the spinner stayed on `thinking` with no
`TurnComplete`, `TurnCancelled` or `Error`.

**Root cause.** The trigger was INC-001: the turn task panicked before emitting its terminator.
Review found four more defects that could produce the same hang without a panic:

1. The SSE idle watchdog (`KENNARI_STREAM_TIMEOUT_S`) was reset by OpenRouter's
   `: OPENROUTER PROCESSING` keep-alive comments, so a stalled generation never timed out.
2. `data: [DONE]` did not end the read loop. A provider that kept the socket open stalled the turn.
3. No wall-clock limit on one model response.
4. Turn exits (done / cancel / guard stop / step budget / LLM error) each emitted their own events,
   and a panic emitted none.

**Fix** (`llm.rs`, `agent.rs`, `main.rs`):
- The idle watchdog counts only real progress: content, reasoning, tool-call deltas and usage. It
  fails over to the next model on expiry.
- `[DONE]` ends the read immediately.
- `KENNARI_TURN_TIMEOUT_S` (default 180 s) limits each model response, including failover. When it
  fires, the turn ends with an error that names the variable.
- Every exit goes through one `TurnEnd` path: at most one `Error`, then exactly one `TurnComplete` or
  `TurnCancelled`.
- `supervise_turn` turns a panic into `Error` + `TurnComplete` and aborts a cancelled turn that is
  still wedged after 3 s.
- One live turn per session (a new `SendTurn` cancels the old one). Turns are cancelled on client
  disconnect, and stale approvals are pruned.

**Regression tests.** `agent::tests::stalled_stream_ends_the_turn_with_a_terminal_error`,
`agent::tests::wall_clock_turn_timeout_ends_the_turn_with_a_terminal_error`,
`llm::tests::stalled_stream_without_fallback_is_a_clean_timeout_error`, plus terminal-event
determinism, panic and stuck-turn supervisor tests.

**Open decision.** The 180 s limit applies to each model response, not to the whole multi-step task.
A whole-task limit would kill legitimate long build/test runs.

---

## INC-003 — `supervisor.rs` UTF-8 slice panic in `detect_url`

- **Severity:** medium. Because of INC-002's supervisor, it ended the turn with an `Error` instead of
  hanging.
- **Seen:** 2026-12-19 in `/tmp/kennarid.log` (daemon PID 264552).
- **Fixed:** 2026-12-19 00:54:36, `kennarid` restarted as **PID 266292** (the v0.1 benchmark
  baseline, see [benchmarks.md](benchmarks.md)). 159 tests.

**Symptom.**

```text
crates/kennari-exec/src/supervisor.rs:175:28: start byte index 107 is not a char boundary; it is inside '—' (bytes 106..109 of string)
```

**Root cause.** `detect_url` scanned background-process output byte by byte but tested
`text[i..].starts_with("https://")`. Any `i` inside a multibyte character panicked. Ordinary
dev-server output such as `✓ Compiled — ready` was enough to trigger it. A related cosmetic issue
was in `tail()`: cutting a log mid-character produced a leading `�`.

**Fix.** `detect_url` compares raw bytes (`as_bytes()`), which cannot panic. `tail()` skips UTF-8
continuation bytes (`0b10xx_xxxx`) so it starts on a whole character.

**Regression test.** `supervisor::tests::multibyte_utf8_output_never_panics` covers `—`, `✓`, `é`,
every start offset of a mixed string, and `tail()` at every length from 1 to 20. With the old
slicing temporarily restored, it fails with the original panic.

**Workspace sweep** (every range slice and `split_at` in `crates/`). Nothing else needed changing:
`llm.rs` slices at found or boundary-checked positions; `agent.rs` `truncate` and the 4000-byte
chunk use `floor_char_boundary` / `ceil_char_boundary`; `detect_port` slices over scanned ASCII
digits; `pid_alive` splits after a found `)`; `plugins.rs` `truncate(64)` runs on ASCII-reduced
names; CLI code slices at found markers or on `Vec<char>`.

**Standing rule (from INC-001 and INC-003).** Never byte-index a `&str` that holds model, tool or
process output. Use `floor_char_boundary` / `ceil_char_boundary`, `char_indices`, or compare on
`as_bytes()`. New code that slices such text needs a multibyte test.
