# Kennari CLI: design critique and recommendations

**Score: 5.6 / 10.** Great poster, average instrument. The brand is memorable, but it takes space and attention from the work.

Based on one screenshot (1345 × 1216 px). Contrast was measured from its pixels against the `#24273a` background. The input box, error states and final answer were not visible, so they are not scored.

## Scorecard

| Area | Score | Why |
|---|---|---|
| Brand identity | 8.5 | Red → orange → cream gradient is distinctive and consistent |
| Typography | 7 | Bold verbs, lighter arguments, clean monospace grid |
| Colour | 6 | Good palette, but orange means brand, heading, mode and every tool bullet |
| Activity log | 5.5 | Clear verbs, but all 23 rows have similar weight |
| Hierarchy | 5 | The eye lands on logo, then mascot, then your request |
| Copy | 5 | Jargon, repetition, plural bugs |
| Trust and safety | 5 | Autopilot reads as decoration, not a warning |
| Layout | 4.5 | Banner uses about 48% of the visible height |
| Accessibility | 4 | Key labels are too dim |

The total is a plain average.

## What already works: keep it

- The warm gradient. It is recognisable at a glance.
- One bold verb per action: `READ`, `SHELL`, `SEARCH`.
- Thinking is collapsed by default.
- Mode, model, branch and folder are all shown at launch.

## Problems, by priority

### P0: fix first

| Problem | Evidence | Fix |
|---|---|---|
| Banner is too tall | About 30 rows before the first useful line | Keep the box, shrink it to 8 rows; big scorpion on first launch only |
| Labels are too dim | `#918450` is 3.94:1; WCAG AA asks for 4.5:1 | `#b0a89c`, which is 6.26:1 and already in your UI |
| Log is flat | 15 tool rows and 8 thinking rows, similar weight | Group neighbouring calls of the same kind |
| Autopilot looks harmless | Same orange as headings | Give it the warning colour, always visible |

### P1: clarity

| Problem | Fix |
|---|---|
| "PLAN" shows the prompt, not a plan | Label it as the request, or show real steps |
| `eyes off`, but the tagline advertises "local Eyes" | Delete the tagline |
| "Eyes" and `/vision` name one feature | Say "vision" everywhere |
| "Ctrl+T or /think to expand" appears 8 times | Show it once, in the footer |
| `(exit 0)` on every shell row | Quiet on success, loud on failure |
| `SEARCH` has no query | Show what was searched |
| `/stop` is last in the list | Keep `esc stop` always visible |

### P2: polish

| Problem | Fix |
|---|---|
| Grey logo shadow fills the gaps, so NN reads as HH | Remove it, or add a column between letters |
| Scorpion is hard to recognise: the banner prints only every second row of the original art (22 of 44) | Use the braille versions below, which keep the whole shape |
| Banner is centred, everything else is left-aligned | Left-align it all |
| Bright orange frame competes with the content | Grey frame, `#6e738d` |
| `▸` marks a heading and collapsed rows | Use it only for "expandable" |
| `/mode` and `/skills` descriptions are cut off | Shorten the text |
| `1 lines` | `1 line` |

## Target layout

The edit, failure and status numbers are sample data.

```text
╭─ ◈ kennari ────────────────────────────────────────────────────────────╮
│ ⢶⣇⠀⠀⡀⠀⢀⠀⠀⣸⡶   deepseek-v4.1-flash                                      │
│ ⢀⡙⠓⠒⡏⣿⣿⠒⠚⢋⡀   autopilot                                                │
│ ⠀⢉⣭⣥⢸⣿⡇⣬⣭⡉⠀   ~/hermes-core/test · master                              │
│ ⠀⠈⠠⠶⠂⣿⠐⠶⠄⠁⠀   7 skills · vision off                                    │
│ ⠀⠀⠀⠀⢠⠏⢀⠀⠀⠀⠀                                                            │
│ ⠀⠀⠀⠀⠳⣤⠞⠁⠀⠀⠀   / for commands                                           │
╰────────────────────────────────────────────────────────────────────────╯

› carry on with the todo-app and if its ready just let me know

✓ Explored  1 folder, 1 search
✓ Ran       find todo-app -type f …
✓ Read      6 files  ▸
✓ Ran       6 commands  ▸
✓ Edited    src/app/page.tsx  +48 −12
✗ Failed    npm run build · exit 1
  │ page.tsx:31 Property 'done' is missing in type 'Todo'
✓ Edited    src/lib/types.ts  +1 −0
✓ Ran       npm run build

── kennari ───────────────────────────────────────────────────────────────
The todo-app is ready. The build passes.
Run it with npm run dev.
──────────────────────────────────────────────────────────────────────────

╭────────────────────────────────────────────────────────────────────────╮
│ ›                                                                      │
╰────────────────────────────────────────────────────────────────────────╯
autopilot · step 18/50 · 1m 12s · 18% context       esc stop · ^T thinking
```

On first launch, or with `--splash`, show the big one above the box:

```text
⢀⣤⠆⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠰⣤⡀
⠻⣷⣄⠀⠀⠀⢠⡀⠀⢀⡄⠀⠀⠀⣠⣾⠟
⠀⠙⣿⣇⣀⣀⣨⣴⣶⣦⣅⣀⣀⣼⣿⠋⠀
⢀⠀⠈⠛⠛⠋⢫⢸⣿⣿⣿⠙⠛⠛⠁⠀⡀
⠈⢳⣤⣤⣤⡄⢹⣸⣿⣿⡟⢠⣤⣤⣤⡞⠁
⠀⠀⠉⠉⠉⠀⠀⣹⣿⣏⠀⠀⠉⠉⠉⠀⠀
⠀⠀⢠⡾⠿⠿⠷⠿⣿⠿⠾⠿⠿⢷⡄⠀⠀
⠀⠀⠋⠀⠀⣠⣄⢰⣶⡆⣠⣄⠀⠀⠙⠀⠀
⠀⠀⠀⠀⢸⠟⠁⠠⣶⠄⠈⠻⡇⠀⠀⠀⠀
⠀⠀⠀⠀⠈⠀⠀⠰⣶⠆⠀⠀⠁⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⣴⠂⠀⠀⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⣰⠏⠀⠐⣦⠀⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠹⣦⠀⣠⡞⠁⠀⠀⠀⠀⠀
⠀⠀⠀⠀⠀⠀⠀⠈⢿⠟⠀⠀⠀⠀⠀⠀⠀
```

### Box rules

Box what stays still. Leave what moves unboxed.

| Part | Box? | Why |
|---|---|---|
| Welcome | Yes, 8 rows | Identity and session info, seen once |
| Tool log | No | 15 boxes would be noisier than today |
| Final answer | Top and bottom lines only | Easy to find, and side borders don't get copied with the code |
| Input | Yes | Shows where to type |
| Approval or error | Yes, yellow or red | It should interrupt |

Everyday borders are grey, so a yellow or red one means something.

## Doing it on Hermes

Stock Hermes has no SESSION or COMMANDS panel, so Kennari's layout looks like custom code on top. That splits the work:

```text
Does Kennari still use Hermes' own config and skin engine?
├─ yes → steps 1 and 2 are config only
└─ no  → copy the same values into your renderer
Either way → steps 3 and 4 are code
```

### Step 1: config

In `~/.hermes/config.yaml`:

```yaml
display:
  compact: false         # keep the box; true swaps it for a single line
  tool_progress: new     # show a tool only when it changes, skip repeats
  bell_on_complete: true # rings when it's done
  skin: kennari
```

`tool_progress` set here also applies to every messaging platform you connect. Use `/verbose` to change it at runtime instead.

### Step 2: skin

Save as `~/.hermes/skins/kennari.yaml`, then run `/skin kennari`. Missing keys inherit from the default skin.

```yaml
name: kennari
description: Warm, quiet, readable
colors:
  # brand: logo and prompt only
  banner_title: "#ff8a3d"
  banner_accent: "#ff8a3d"
  ui_accent: "#ff8a3d"
  prompt: "#ff8a3d"
  # content
  banner_text: "#f0e2d2"
  status_bar_text: "#f0e2d2"
  # metadata
  banner_dim: "#b0a89c"
  ui_label: "#b0a89c"
  status_bar_dim: "#b0a89c"
  session_label: "#b0a89c"
  # borders
  banner_border: "#6e738d"
  input_rule: "#6e738d"
  response_border: "#6e738d"
  session_border: "#6e738d"
  # state
  ui_ok: "#a6da95"
  ui_warn: "#eed49f"
  ui_error: "#ed8796"
  status_bar_good: "#a6da95"
  status_bar_warn: "#eed49f"
  status_bar_critical: "#ed8796"
  status_bar_bg: "#1e2030"
branding:
  agent_name: "Kennari"
  welcome: "Type a request, or / for commands."
  prompt_symbol: "›"
tool_prefix: "│"
```

| Meaning | Colour | Contrast on `#24273a` |
|---|---|---|
| Brand | `#ff8a3d` | 6.28 |
| Content | `#f0e2d2` | 11.58 |
| Metadata | `#b0a89c` | 6.26 |
| Done | `#a6da95` | 9.17 |
| Running, autopilot | `#eed49f` | 10.20 |
| Failed | `#ed8796` | 5.96 |
| Borders only, never text | `#6e738d` | 3.15 |

### Step 3: add the scorpion and shrink the box

Use `kennari_scorpion.py`. Both sizes are converted from the original 52 × 44 art.

```text
launch → first time, or --splash? → yes → big scorpion (14 rows)
                                  ↓
                              small box (8 rows) → under 60 columns? → box without scorpion
```

Replace the current banner call with:

```python
from kennari_scorpion import show

show(console, force_splash=args.splash, model=model, mode=mode,
     cwd=cwd, branch=branch, skills=len(skills), vision="off")
```

Each braille character holds 2 × 4 dots, so it carries far more detail than one `@` or `#`. Never resize the art by skipping rows; switch to the other size instead.

### Step 4: group the log

```text
tool event → kind → same kind as the last row? → merge
                  → failed? → own row, red, with the error
```

```python
from itertools import groupby

KIND = {"LIST": "Explored", "SEARCH": "Explored", "READ": "Read",
        "SHELL": "Ran", "EDIT": "Edited"}

def group(events):
    """events: dicts with 'tool', 'arg' and 'exit' (0 = success)."""
    def key(pair):
        i, e = pair
        # a unique key per failure, so failures never merge
        return ("Failed", i) if e["exit"] else (KIND.get(e["tool"], e["tool"]), None)

    for (label, _), items in groupby(enumerate(events), key):
        yield label, [e for _, e in items]
```

Run on the 23 log rows in the screenshot, this gives 4 rows, with thinking moved behind Ctrl+T.

## Worth studying

| Tool | Borrow |
|---|---|
| Claude Code | Focus view: your prompt, one line of tool activity, the answer |
| OpenCode | A `system` theme built from the user's own terminal colours |
| Crush | Strong personality that stays out of the way of the work |
| lazygit | A footer that shows only the keys that work right now |

## Done when

- [ ] The welcome box is 8 rows or fewer
- [ ] Someone new says "scorpion" without a hint
- [ ] Only the welcome, answer, input and alerts have borders
- [ ] All text is at least 4.5:1
- [ ] A failure is obvious with colour turned off (`NO_COLOR=1`)
- [ ] Nothing important is cut off at 80 columns
- [ ] You can tell mode, step and how to stop without scrolling
