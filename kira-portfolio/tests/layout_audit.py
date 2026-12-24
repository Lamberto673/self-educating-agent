"""Layout audit — geometry, overflow and text-clipping checks across viewports.

Substitute for eyeballing the page: catches off-screen content, horizontal
scrollbars, collapsed sections and clipped text.

Optional dev tooling:
    python3 -m pip install playwright && playwright install chromium
    python3 tests/layout_audit.py [url]
"""
import json, sys
from playwright.sync_api import sync_playwright

URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8087/"
VIEWPORTS = [(320, 720), (390, 844), (768, 1024), (1440, 900), (1920, 1080)]

AUDIT = r"""
() => {
  const out = {};
  const de = document.documentElement;

  out.hOverflowPx = Math.round(de.scrollWidth - window.innerWidth);
  out.docHeight = de.scrollHeight;

  // widest offenders if we do overflow
  if (out.hOverflowPx > 2) {
    const bad = [];
    document.querySelectorAll('body *').forEach(el => {
      const r = el.getBoundingClientRect();
      if (r.width === 0) return;
      const right = r.right + window.scrollX;
      if (right > de.scrollWidth - 2 || r.left + window.scrollX < -2) {
        bad.push({ tag: el.tagName, cls: (el.className || '').toString().slice(0, 44),
                   left: Math.round(r.left), right: Math.round(right) });
      }
    });
    out.hOverflowers = bad.slice(0, 6);
  }

  // every major section must occupy real space
  out.sections = {};
  ['#hero', '#about', '#abilities', '#timeline', '#gallery', '#contact'].forEach(sel => {
    const el = document.querySelector(sel);
    if (!el) { out.sections[sel] = 'MISSING'; return; }
    const r = el.getBoundingClientRect();
    out.sections[sel] = { w: Math.round(r.width), h: Math.round(r.height) };
  });

  // clipped text (ignoring intentional masks / overflow-hidden art boxes)
  // .btn is excluded on purpose: overflow:hidden there clips the ::before
  // colour-fill that slides up from below the button.
  const skip = ['line-mask', 'portrait__frame', 'gal__art', 'marquee', 'loader',
                'grain', 'vignette', 'timeline__viewport', 'progress', 'btn'];
  const clipped = [];
  document.querySelectorAll('p, h1, h2, h3, li, b, figcaption, label, .btn, .sec-title, .card__body').forEach(el => {
    const cs = getComputedStyle(el);
    const box = el.closest('.line-mask, .portrait__frame, .gal__art, .marquee, .loader, .timeline__viewport');
    if (box) return;
    if (skip.some(s => (el.className || '').toString().includes(s))) return;
    const hiddenX = cs.overflowX === 'hidden', hiddenY = cs.overflowY === 'hidden';
    if ((hiddenY && el.scrollHeight > el.clientHeight + 2) ||
        (hiddenX && el.scrollWidth  > el.clientWidth  + 2)) {
      clipped.push({ cls: (el.className||'').toString().slice(0,40), text: (el.textContent||'').trim().slice(0,34),
                     sh: el.scrollHeight, ch: el.clientHeight, sw: el.scrollWidth, cw: el.clientWidth });
    }
  });
  out.clippedText = clipped.slice(0, 8);

  // visibility of above-the-fold essentials
  const vis = (sel) => {
    const el = document.querySelector(sel);
    if (!el) return 'MISSING';
    const r = el.getBoundingClientRect();
    if (r.width === 0 || r.height === 0) return 'ZERO-SIZE';
    if (r.bottom < 0 || r.top > window.innerHeight) return 'OFFSCREEN';
    return { w: Math.round(r.width), h: Math.round(r.height) };
  };
  out.aboveFold = {
    nav: vis('#nav'),
    title: vis('.hero__title'),
    portrait: vis('#portrait'),
    meta: vis('.hero__meta'),
    actions: vis('.hero__actions')
  };

  // nav vs title overlap
  const nav = document.querySelector('.nav').getBoundingClientRect();
  const title = document.querySelector('.hero__title').getBoundingClientRect();
  out.navOverlapsTitle = !(nav.bottom <= title.top || nav.top >= title.bottom);

  // computed colour sanity (did the stylesheet actually apply?)
  const cs = getComputedStyle(document.body);
  out.bodyBg = cs.backgroundColor;
  out.bodyFont = cs.fontFamily.slice(0, 30);
  out.heroTitleSize = getComputedStyle(document.querySelector('.hero__title')).fontSize;
  return out;
}
"""

report = {}
with sync_playwright() as p:
    b = p.chromium.launch()
    for w, h in VIEWPORTS:
        pg = b.new_page(viewport={"width": w, "height": h})
        errs = []
        pg.on("pageerror", lambda e: errs.append(str(e)))
        pg.goto(URL, wait_until="load", timeout=45000)
        pg.wait_for_timeout(4500)   # preloader done
        pg.evaluate("window.scrollTo(0,0)")
        pg.wait_for_timeout(400)
        data = pg.evaluate(AUDIT)
        data["pageerrors"] = errs
        report[f"{w}x{h}"] = data
        pg.close()
    b.close()

print(json.dumps(report, indent=2))

# verdict
print("\n=== VERDICT ===")
for vp, d in report.items():
    probs = []
    if d["hOverflowPx"] > 2:
        probs.append(f"H-OVERFLOW {d['hOverflowPx']}px {d.get('hOverflowers')}")
    if d["pageerrors"]:
        probs.append(f"JS ERRORS {d['pageerrors']}")
    if d["clippedText"]:
        probs.append(f"CLIPPED {d['clippedText']}")
    for sel, v in d["sections"].items():
        if v == "MISSING" or (isinstance(v, dict) and v["h"] < 40):
            probs.append(f"SECTION {sel} -> {v}")
    if d["navOverlapsTitle"]:
        probs.append("nav overlaps hero title")
    if d["bodyBg"] in ("rgba(0, 0, 0, 0)", "transparent"):
        probs.append("stylesheet not applied (transparent body)")
    print(f"{vp}: " + ("OK" if not probs else " | ".join(probs)))
