# Yoshikage Kira — *A Quiet Life*

A scroll-driven character portfolio for **Yoshikage Kira** (JoJo's Bizarre
Adventure), built as a zero-dependency static site. Motion is handled by
**Lenis** (inertial smooth scrolling) and **GSAP 3** (ScrollTrigger, SplitText,
ScrollToPlugin, 3D tilt, custom cursor).

Fan-made, non-commercial character study. Not affiliated with the rights holders.

---

## Run it

No build step, no package manager, no Node required — the libraries are
vendored in `vendor/`.

```bash
cd kira-portfolio
python3 -m http.server 8087
# open http://127.0.0.1:8087/
```

Or use the helper:

```bash
./serve.sh          # defaults to port 8087
./serve.sh 9000     # custom port
```

> Open it over `http://` rather than `file://` — `file://` blocks the vendored
> scripts in some browsers.

---

## Structure

```
kira-portfolio/
├── index.html              # single page, all six sections
├── css/style.css           # design system + layout + responsive rules
├── js/main.js              # all motion: Lenis + GSAP, 14 numbered modules
├── vendor/                 # pinned library builds (works offline)
│   ├── gsap.min.js                 3.13.0
│   ├── ScrollTrigger.min.js        3.13.0
│   ├── SplitText.min.js            3.13.0
│   ├── ScrollToPlugin.min.js       3.13.0
│   └── lenis.min.js                1.1.20
├── assets/preview/         # screenshots from the verification run
├── tests/smoke.py          # behavioural test (headless Chromium)
├── tests/layout_audit.py   # geometry / overflow audit across 5 viewports
└── serve.sh
```

---

## Sections

| # | Section | What it does |
|---|---------|--------------|
| — | Preloader | "Bites the Dust" counter with an SVG heart/ring draw, then a `power4` curtain lift that hands off to the hero |
| 01 | Hero | Masked word reveal, counting stats, parallax glows, pointer-tracked portrait tilt, drifting emblems, orbiting rings, a decrypting "quiet life" line |
| — | Marquee | Infinite loop whose speed and direction react to scroll velocity |
| 02 | Profile | SplitText line reveals, drop cap, animated nail-growth bar chart (GSAP), hoverable fact rows |
| 03 | Stands | Three tilt-reactive cards with SVG emblems, hover glows and stat pop-ins |
| 04 | Record | **Pinned horizontal scroll** — panels travel sideways using `containerAnimation`, with outlined year stamps |
| 05 | Evidence | Six CSS-generated "evidence" plates with parallax art, hover captions and zoom |
| 06 | Contact | Character-by-character headline reveal, floating-label form with validation and a "Killer Queen has already touched your inbox" confirmation |

---

## Motion notes

- **Lenis drives ScrollTrigger.** `ScrollTrigger.update` is bound to Lenis'
  `scroll` event and `lenis.raf` is fed from `gsap.ticker`, so the two stay in
  lockstep instead of fighting each other.
- **Anchor links** are intercepted and routed through `lenis.scrollTo` with a
  nav-height offset.
- **All `[data-tilt]` parents declare `perspective`** — without it GSAP's
  `rotationX/rotationY` renders as a flat skew. The cards, gallery and portrait
  set this on the containing grid (and `.hero__aside` explicitly, since a grid
  container doesn't establish perspective on its own).
- **SplitText waits for `document.fonts.ready`** before splitting. Splitting
  before webfonts load measures stale line breaks and GSAP logs a warning.
- **The marquee's skew tween uses `overwrite: 'auto'`**, not `true`. With
  `overwrite: true` GSAP kills *all* tweens on the element, including the
  `repeat: -1` loop, and the marquee dies on first scroll.
- **Accessibility:** `prefers-reduced-motion: reduce` short-circuits the whole
  motion layer — the loader is dismissed and content renders statically.

### Interactions

| Trigger | Result |
|---------|--------|
| Scroll | Progress bar, nav state, section highlighting, parallax, pinned timeline |
| Hover | Contextual cursor labels (`do not touch`, `inspect`, `release`…), tilt, card glows |
| `B` key | Inverts the page for a moment |
| Form submit | Validates, then animates and resets |

---

## Tests

Optional dev tooling — the site itself needs none of this.

```bash
python3 -m pip install playwright && playwright install chromium
python3 -m http.server 8087 &          # must be serving
python3 tests/smoke.py                 # behaviour + console/page errors
python3 tests/layout_audit.py          # geometry at 320/390/768/1440/1920
```

`smoke.py` verifies the loader hands off, counters reach their targets, the
pinned track actually translates, the form validates both paths, the mobile
menu opens, and no console errors or page errors occur.

`layout_audit.py` checks horizontal overflow, section geometry, clipped text,
nav/title overlap, and whether the stylesheet actually applied — reporting
`OK` per viewport.

### Verified state

```
5/5 viewports OK (320x720 → 1920x1080)   h-overflow 0px
0 console messages   0 page errors
GSAP 3.13.0 · Lenis 1.1.20 · 57 ScrollTriggers active
```

---

## Customising

Palette and type live in one place, `:root` in `css/style.css`:

```css
--pink:  #ff4d9d;   /* primary accent   */
--gold:  #e8c07d;   /* secondary accent */
--ink:   #08060c;   /* page background  */
--serif: "Cinzel", serif;    /* display */
--sans:  "Inter", sans-serif; /* body    */
```

Fonts load from Google Fonts with a system-serif / system-sans fallback, so the
site degrades gracefully offline. Vendored JS means **motion** works offline
too — only the webfonts need a connection.
