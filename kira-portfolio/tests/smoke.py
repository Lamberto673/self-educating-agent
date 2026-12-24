"""Headless smoke test for the Kira portfolio.

Optional dev tooling — requires playwright:
    python3 -m pip install playwright && playwright install chromium
    python3 tests/smoke.py [url]
"""
import json, os, sys
from playwright.sync_api import sync_playwright

URL = sys.argv[1] if len(sys.argv) > 1 else "http://127.0.0.1:8087/"
OUT = os.environ.get("SHOT_DIR", "/tmp/shots")
os.makedirs(OUT, exist_ok=True)

report = {"console": [], "pageerrors": [], "checks": {}}

with sync_playwright() as p:
    b = p.chromium.launch()
    pg = b.new_page(viewport={"width": 1440, "height": 900})

    pg.on("console", lambda m: report["console"].append(f"{m.type}: {m.text}")
          if m.type in ("error", "warning") else None)
    pg.on("pageerror", lambda e: report["pageerrors"].append(str(e)))

    pg.goto(URL, wait_until="load", timeout=45000)
    pg.wait_for_timeout(4200)          # let the preloader hand off
    pg.wait_for_timeout(2800)          # let the hero intro + counters settle

    def check(name, expr):
        try:
            report["checks"][name] = pg.evaluate(expr)
        except Exception as e:
            report["checks"][name] = f"ERR {e}"

    check("lenis_present", "typeof window.Lenis !== 'undefined'")
    check("gsap_version", "gsap.version")
    check("scrolltrigger_loaded", "!!gsap.core.globals().ScrollTrigger")
    check("splittext_loaded", "!!gsap.core.globals().SplitText")
    check("splittext_plugin_active", "typeof window.SplitText !== 'undefined'")
    check("loader_hidden", "getComputedStyle(document.getElementById('loader')).display")
    check("body_unlocked", "!document.body.classList.contains('is-loading')")
    check("hero_word_animated", "getComputedStyle(document.querySelector('[data-hero-word]')).transform !== 'none'")
    check("counters_done", "[...document.querySelectorAll('[data-count]')].map(e=>e.textContent)")
    check("nailbars_count", "document.querySelectorAll('#nailBars i').length")
    check("split_lines", "document.querySelectorAll('.split-line').length")
    check("split_chars", "document.querySelectorAll('.char').length")
    check("marquee_moving", "gsap.getProperty('.marquee__track','x') !== 0")
    check("marquee_loop_alive", "gsap.getTweensOf('.marquee__track').filter(t=>t.repeat()===-1).length")
    check("scrolltrigger_count", "ScrollTrigger.getAll().length")
    check("timeline_pinned", "!!ScrollTrigger.getAll().find(s=>s.pin)")
    check("doc_height", "document.documentElement.scrollHeight")

    pg.screenshot(path=f"{OUT}/01-hero.png")

    h = pg.evaluate("document.documentElement.scrollHeight")
    for i, frac in enumerate([0.18, 0.32, 0.42, 0.58, 0.75, 0.92]):
        pg.evaluate(f"window.scrollTo(0, {int(h*frac)})")
        pg.wait_for_timeout(900)
        pg.screenshot(path=f"{OUT}/s{i+1}-{int(frac*100)}.png")

    check("track_x_after_scroll", "gsap.getProperty('#timelineTrack','x')")
    check("progress_width", "document.getElementById('progressBar').style.width")
    check("nav_stuck", "document.getElementById('nav').classList.contains('is-stuck')")

    pg.evaluate("window.scrollTo(0, document.documentElement.scrollHeight)")
    pg.wait_for_timeout(700)
    pg.fill("#f-name", "Jotaro")
    pg.fill("#f-email", "not-an-email")
    pg.fill("#f-msg", "I know what you did.")
    pg.click("button[type=submit]")
    pg.wait_for_timeout(500)
    check("form_bad_msg", "document.getElementById('formMsg').textContent")
    pg.fill("#f-email", "jotaro@spw.org")
    pg.click("button[type=submit]")
    pg.wait_for_timeout(600)
    check("form_ok_msg", "document.getElementById('formMsg').textContent")
    pg.screenshot(path=f"{OUT}/07-form.png")

    pg2 = b.new_page(viewport={"width": 390, "height": 844})
    pg2.on("pageerror", lambda e: report["pageerrors"].append("mobile: " + str(e)))
    pg2.goto(URL, wait_until="load", timeout=45000)
    pg2.wait_for_timeout(4200)
    pg2.screenshot(path=f"{OUT}/08-mobile-hero.png")
    report["checks"]["mobile_menu_display"] = pg2.evaluate(
        "getComputedStyle(document.getElementById('navMenu')).display")
    pg2.click("#navMenu")
    pg2.wait_for_timeout(900)
    report["checks"]["mobile_menu_open"] = pg2.evaluate(
        "document.querySelector('.nav__links').classList.contains('is-open')")
    pg2.screenshot(path=f"{OUT}/09-mobile-menu.png")
    report["checks"]["mobile_h_overflow"] = pg2.evaluate(
        "document.documentElement.scrollWidth > window.innerWidth + 2")

    b.close()

print(json.dumps(report, indent=2))
