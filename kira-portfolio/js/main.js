/* ============================================================
   Yoshikage Kira — A Quiet Life
   Motion layer: Lenis (smooth scroll) + GSAP (everything else)
   ============================================================ */

(function () {
  'use strict';

  const reduced = window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  const hasGSAP = typeof window.gsap !== 'undefined';

  /* ---------- graceful fallback: no GSAP / reduced motion ---------- */
  if (!hasGSAP || reduced) {
    document.body.classList.remove('is-loading');
    const loader = document.getElementById('loader');
    if (loader) loader.style.display = 'none';
    const mq = document.getElementById('marqueeA');
    if (mq) mq.style.transform = 'translateX(0)';
    return;
  }

  const gsap = window.gsap;
  gsap.registerPlugin(window.ScrollTrigger, window.SplitText, window.ScrollToPlugin);

  const $  = (s, c) => (c || document).querySelector(s);
  const $$ = (s, c) => Array.from((c || document).querySelectorAll(s));

  /* ============================================================
     1. LENIS — inertial smooth scroll, wired into ScrollTrigger
     ============================================================ */
  let lenis = null;

  function initLenis() {
    if (typeof window.Lenis === 'undefined') return;

    lenis = new window.Lenis({
      duration: 1.15,
      easing: (t) => Math.min(1, 1.001 - Math.pow(2, -10 * t)),
      smoothWheel: true,
      touchMultiplier: 1.6,
      wheelMultiplier: 1,
      lerp: 0.09
    });

    // Drive ScrollTrigger from Lenis instead of native scroll events
    lenis.on('scroll', window.ScrollTrigger.update);
    gsap.ticker.add((time) => lenis.raf(time * 1000));
    gsap.ticker.lagSmoothing(0);

    // Anchor links -> animated Lenis scroll
    $$('a[href^="#"]').forEach((a) => {
      a.addEventListener('click', (e) => {
        const id = a.getAttribute('href');
        if (!id || id === '#') return;
        const target = document.querySelector(id);
        if (!target) return;
        e.preventDefault();
        closeMenu();
        lenis.scrollTo(target, { offset: -70, duration: 1.4 });
      });
    });
  }

  /* ============================================================
     2. PRELOADER — counter, sweep, then hand over to the hero
     ============================================================ */
  function preload() {
    const loader = $('#loader');
    const fill   = $('#loaderFill');
    const count  = $('#loaderCount');
    const ring   = $('.lm-ring');
    const heart  = $('.lm-heart');

    const tl = gsap.timeline({ defaults: { ease: 'power2.inOut' } });

    const counter = { v: 0 };

    tl.from('#loaderMark', { scale: 0.7, opacity: 0, duration: 1, ease: 'power3.out' }, 0)
      .from('.loader__label', { y: 14, opacity: 0, duration: .6 }, .2)
      .fromTo(ring, { strokeDasharray: 330, strokeDashoffset: 330 },
                    { strokeDashoffset: 0, duration: 1.6 }, .2)
      .fromTo(heart, { strokeDasharray: 300, strokeDashoffset: 300, opacity: 1 },
                     { strokeDashoffset: 0, duration: 1.4 }, .5)
      .to(counter, {
        v: 100, duration: 2.1, ease: 'power1.inOut',
        onUpdate() { if (count) count.textContent = Math.round(counter.v); }
      }, .1)
      .to(fill, { width: '100%', duration: 2.1, ease: 'power1.inOut' }, .1)
      .to('.loader__inner', { y: -24, opacity: 0, duration: .6, ease: 'power3.in' }, '+=0.15')
      .to(loader, {
        yPercent: -100, duration: 1, ease: 'power4.inOut',
        onStart() { document.body.classList.remove('is-loading'); }
      }, '-=0.25')
      .set(loader, { display: 'none' });

    return tl;
  }

  /* ============================================================
     3. CURSOR — custom pointer with contextual labels
     ============================================================ */
  function initCursor() {
    if (window.matchMedia('(hover: none)').matches) return;

    const cursor = $('#cursor');
    const dot    = $('.cursor__dot', cursor);
    const ring   = $('.cursor__ring', cursor);
    const label  = $('.cursor__label', cursor);

    const labels = {
      open: 'open', read: 'read', touch: 'do not touch', release: 'release',
      reset: 'reset', zoom: 'inspect', send: 'send', down: 'descend'
    };

    const dotX  = gsap.quickSetter(dot,  'x', 'px');
    const dotY  = gsap.quickSetter(dot,  'y', 'px');
    const ringX = gsap.quickSetter(ring, 'x', 'px');
    const ringY = gsap.quickSetter(ring, 'y', 'px');
    const labX  = gsap.quickSetter(label,'x', 'px');
    const labY  = gsap.quickSetter(label,'y', 'px');

    const pointer = { x: innerWidth / 2, y: innerHeight / 2 };
    const trail   = { x: pointer.x, y: pointer.y };

    window.addEventListener('pointermove', (e) => {
      pointer.x = e.clientX;
      pointer.y = e.clientY;
      dotX(pointer.x); dotY(pointer.y);
      labX(pointer.x); labY(pointer.y);
    }, { passive: true });

    // trailing ring spring
    gsap.ticker.add(() => {
      trail.x += (pointer.x - trail.x) * 0.16;
      trail.y += (pointer.y - trail.y) * 0.16;
      ringX(trail.x); ringY(trail.y);
    });

    // hover states
    document.addEventListener('mouseover', (e) => {
      const el = e.target.closest('a, button, [data-cursor], input, textarea, .card, .gal__item');
      if (!el) { cursor.classList.remove('is-hover', 'is-label'); return; }

      const key = el.getAttribute && el.getAttribute('data-cursor');
      if (key && labels[key]) {
        label.textContent = labels[key];
        cursor.classList.add('is-label', 'is-hover');
      } else {
        cursor.classList.add('is-hover');
        cursor.classList.remove('is-label');
      }
    });

    document.addEventListener('mouseout', (e) => {
      if (!e.relatedTarget) cursor.classList.remove('is-hover', 'is-label');
    });

    window.addEventListener('pointerdown', () => gsap.to(ring, { scale: .78, duration: .18 }));
    window.addEventListener('pointerup',   () => gsap.to(ring, { scale: 1,   duration: .3, ease: 'power3.out' }));
  }

  /* ============================================================
     4. HERO — masked word reveal, parallax, floating portrait
     ============================================================ */
  function heroIntro() {
    const tl = gsap.timeline({ defaults: { ease: 'power4.out' } });

    tl.from('[data-hero-word]', {
        yPercent: 118, duration: 1.35, stagger: .12
      })
      .from('[data-hero-sub]', { y: 26, opacity: 0, duration: 1 }, '-=0.95')
      .from('.hero__meta-item', { y: 24, opacity: 0, duration: .8, stagger: .1 }, '-=0.7')
      .from('.hero__actions > *', { y: 20, opacity: 0, duration: .7, stagger: .1 }, '-=0.6')
      .from('.hero__eyebrow', { y: 14, opacity: 0, duration: .6 }, '-=1.1')
      .from('#portrait', { y: 60, opacity: 0, rotateY: -14, duration: 1.3 }, '-=1.1')
      .from('.portrait__caption', { opacity: 0, y: 12, duration: .8 }, '-=0.7')
      .from('.hero__scroll', { opacity: 0, y: 12, duration: .6 }, '-=0.4');

    // number tickers
    $$('[data-count]').forEach((el) => {
      const end = parseFloat(el.getAttribute('data-count')) || 0;
      const o = { v: 0 };
      gsap.to(o, {
        v: end, duration: 1.8, delay: .5, ease: 'power2.out',
        onUpdate() { el.textContent = Math.round(o.v); }
      });
    });

    return tl;
  }

  function heroParallax() {
    const depths = $$('[data-depth]');
    if (!depths.length) return;

    gsap.to(depths, {
      yPercent: (i, el) => -34 * parseFloat(el.getAttribute('data-depth') || 0.2),
      ease: 'none',
      scrollTrigger: { trigger: '#hero', start: 'top top', end: 'bottom top', scrub: true }
    });

    gsap.to('.hero__content', {
      yPercent: -12, opacity: 0.35, ease: 'none',
      scrollTrigger: { trigger: '#hero', start: 'top top', end: 'bottom top', scrub: true }
    });

    // pointer-driven tilt on the portrait card
    const portrait = $('#portrait');
    if (portrait && !window.matchMedia('(hover: none)').matches) {
      const rX = gsap.quickTo(portrait, 'rotationX', { duration: .8, ease: 'power3.out' });
      const rY = gsap.quickTo(portrait, 'rotationY', { duration: .8, ease: 'power3.out' });

      window.addEventListener('pointermove', (e) => {
        const px = (e.clientX / innerWidth  - 0.5) * 2;
        const py = (e.clientY / innerHeight - 0.5) * 2;
        rY(px * 12);
        rX(-py * 10);
      }, { passive: true });

      gsap.to(portrait, {
        y: -22, duration: 4.5, ease: 'sine.inOut', yoyo: true, repeat: -1
      });
    }

    // slow floating of the portrait emblems
    gsap.to('.pa--tie', { y: -5, duration: 3, ease: 'sine.inOut', yoyo: true, repeat: -1 });
    gsap.to('.pa--crown', { y: -7, duration: 3.6, ease: 'sine.inOut', yoyo: true, repeat: -1, delay: .2 });
    gsap.fromTo('.pa--skull', { opacity: .35 }, { opacity: .8, duration: 2.4, ease: 'sine.inOut', yoyo: true, repeat: -1 });
  }

  /* ============================================================
     5. SCRAMBLE — the "quiet life" line decrypts itself
     ============================================================ */
  function initScramble() {
    const el = $('[data-scramble]');
    if (!el) return;

    const original = el.textContent;
    const glyphs = 'キラ★□█▓▒░#@$%&*/\\|=+<>';
    let tween = null;

    const scramble = () => {
      const state = { p: 0 };
      tween && tween.kill();
      tween = gsap.to(state, {
        p: 1, duration: 1.1, ease: 'none',
        onUpdate() {
          const revealed = Math.floor(state.p * original.length);
          let out = original.slice(0, revealed);
          for (let i = revealed; i < original.length; i++) {
            out += glyphs[Math.floor(Math.random() * glyphs.length)];
          }
          el.textContent = out;
          el.style.setProperty('--hl', state.p.toFixed(3));
        },
        onComplete() { el.textContent = original; }
      });
    };

    // decrypt once when it scrolls into view…
    ScrollTrigger.create({
      trigger: el, start: 'top 92%', once: true, onEnter: scramble
    });

    // …and again on hover, for the fun of it
    el.addEventListener('mouseenter', scramble);
  }

  /* ============================================================
     6. SECTION REVEALS — SplitText headings + staggered bodies
     ============================================================ */
  function reveals() {
    // headline line reveals — SplitText must wait for webfonts or it
    // measures stale line breaks (and GSAP warns about it)
    const splitHeadings = () => {
      $$('[data-split="lines"]').forEach((el) => {
        const split = new window.SplitText(el, { type: 'lines', linesClass: 'split-line' });
        split.lines.forEach((line) => {
          const mask = document.createElement('span');
          mask.className = 'line-mask';
          line.parentNode.insertBefore(mask, line);
          mask.appendChild(line);
        });

        gsap.from(split.lines, {
          yPercent: 110, opacity: 0, duration: 1.15, stagger: .12, ease: 'power4.out',
          scrollTrigger: { trigger: el, start: 'top 88%', once: true }
        });
      });

      // character reveal for the contact headline
      $$('[data-split="chars"]').forEach((el) => {
        const split = new window.SplitText(el, { type: 'chars,words,lines', charsClass: 'char' });
        gsap.from(split.chars, {
          yPercent: 120, opacity: 0, rotateZ: 4, duration: .9, stagger: .018, ease: 'power3.out',
          scrollTrigger: { trigger: el, start: 'top 86%', once: true }
        });
      });
    };

    const fontsReady = (document.fonts && document.fonts.ready)
      ? document.fonts.ready
      : Promise.resolve();

    fontsReady.then(() => {
      splitHeadings();
      ScrollTrigger.refresh();
    });

    // generic fade-up
    gsap.utils.toArray('[data-reveal]').forEach((el) => {
      gsap.from(el, {
        y: 40, opacity: 0, duration: 1, ease: 'power3.out',
        scrollTrigger: { trigger: el, start: 'top 90%', once: true }
      });
    });

    // about copy
    gsap.from('.about__col p', {
      y: 30, opacity: 0, duration: .9, stagger: .12, ease: 'power3.out',
      scrollTrigger: { trigger: '.about__col', start: 'top 85%', once: true }
    });

    // facts rows
    gsap.from('.facts li', {
      x: -24, opacity: 0, duration: .7, stagger: .09, ease: 'power3.out',
      scrollTrigger: { trigger: '.facts', start: 'top 90%', once: true }
    });

    // card entrance
    gsap.from('.card', {
      y: 70, opacity: 0, scale: .97, duration: 1.1, stagger: .16, ease: 'power3.out',
      scrollTrigger: { trigger: '#cards', start: 'top 82%', once: true }
    });

    // stat letters pop
    gsap.from('.card__stats b', {
      scale: .4, opacity: 0, duration: .8, stagger: .05, ease: 'back.out(2.2)',
      scrollTrigger: { trigger: '#cards', start: 'top 70%', once: true }
    });

    // gallery stagger with a slight rotation
    gsap.from('.gal__item', {
      y: 60, opacity: 0, rotateX: 8, duration: 1.1, stagger: .1, ease: 'power3.out',
      scrollTrigger: { trigger: '.gal', start: 'top 85%', once: true }
    });

    // contact form fields
    gsap.from('.form .field', {
      y: 30, opacity: 0, duration: .8, stagger: .12, ease: 'power3.out',
      scrollTrigger: { trigger: '.form', start: 'top 88%', once: true }
    });

    gsap.from('.foot', {
      opacity: 0, y: 20, duration: .8,
      scrollTrigger: { trigger: '.foot', start: 'top 95%', once: true }
    });
  }

  /* ============================================================
     7. NAIL GROWTH BARS
     ============================================================ */
  function nailBars() {
    const wrap = $('#nailBars');
    if (!wrap) return;

    const values = [42, 55, 48, 66, 74, 88, 100];
    values.forEach((v, i) => {
      const bar = document.createElement('i');
      bar.style.height = '0%';
      bar.dataset.value = v;
      bar.title = 'Week ' + (41 + i) + ' — ' + v + '%';
      wrap.appendChild(bar);
    });

    gsap.to('#nailBars i', {
      height: (i, el) => el.dataset.value + '%',
      duration: 1.2, stagger: .09, ease: 'power3.out',
      scrollTrigger: { trigger: wrap, start: 'top 88%', once: true }
    });
  }

  /* ============================================================
     8. TILT — subtle 3D response on cards, gallery, nail card
     ============================================================ */
  function initTilt() {
    if (window.matchMedia('(hover: none)').matches) return;

    $$('[data-tilt]').forEach((el) => {
      const rx = gsap.quickTo(el, 'rotationX', { duration: .6, ease: 'power3.out' });
      const ry = gsap.quickTo(el, 'rotationY', { duration: .6, ease: 'power3.out' });
      const ty = gsap.quickTo(el, 'y',         { duration: .6, ease: 'power3.out' });

      el.addEventListener('pointermove', (e) => {
        const r = el.getBoundingClientRect();
        const px = (e.clientX - r.left) / r.width  - 0.5;
        const py = (e.clientY - r.top)  / r.height - 0.5;
        ry(px * 14);
        rx(-py * 12);
        ty(-6);
      });

      el.addEventListener('pointerleave', () => { rx(0); ry(0); ty(0); });
    });
  }

  /* ============================================================
     9. MARQUEE — infinite horizontal loop + scroll skew
     ============================================================ */
  function marquee() {
    const track = $('#marqueeA');
    if (!track) return;

    // measured after webfonts settle, otherwise the loop seam jumps
    let half = track.scrollWidth / 2;
    let loop = null;

    const build = () => {
      half = track.scrollWidth / 2;
      if (!half) return;
      loop && loop.kill();
      gsap.set(track, { x: 0 });
      // the modifier wraps x into (-half, 0] so the seam is invisible
      loop = gsap.to(track, {
        x: -half, duration: 26, ease: 'none', repeat: -1,
        modifiers: { x: (x) => (parseFloat(x) % half) + 'px' }
      });
    };

    build();

    // scroll velocity drives direction & speed
    ScrollTrigger.create({
      onUpdate(self) {
        if (!loop) return;
        const velocity = self.getVelocity();
        gsap.to(loop, {
          timeScale: gsap.utils.clamp(-6, 6, 1 + velocity / 400),
          duration: .5, overwrite: true
        });
        // 'auto' (not true) so this never kills the infinite loop tween
        gsap.to(track, { skewX: gsap.utils.clamp(-6, 6, velocity / -300), duration: .6, overwrite: 'auto' });
      }
    });

    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(() => { ScrollTrigger.refresh(); build(); });
    }
    window.addEventListener('resize', () => { clearTimeout(build._t); build._t = setTimeout(build, 260); });
  }

  /* ============================================================
     10. TIMELINE — pinned horizontal scroll
     ============================================================ */
  function timeline() {
    const section = $('#timeline');
    const track   = $('#timelineTrack');
    if (!section || !track) return;

    const distance = () => Math.max(0, track.scrollWidth - window.innerWidth + 96);

    // the pinning tween — also serves as containerAnimation for the panels
    const scrub = gsap.to(track, {
      x: () => -distance(),
      ease: 'none',
      scrollTrigger: {
        trigger: section,
        start: 'top top',
        end: () => '+=' + distance(),
        pin: true,
        scrub: 1,
        anticipatePin: 1,
        invalidateOnRefresh: true
      }
    });

    // each panel wakes as it travels into frame
    $$('.t-panel').forEach((panel) => {
      gsap.from(panel, {
        opacity: 0, y: 46, duration: .9, ease: 'power3.out',
        scrollTrigger: {
          trigger: panel,
          containerAnimation: scrub,
          start: 'left 95%',
          end: 'right 25%',
          toggleActions: 'play none none reverse'
        }
      });
    });

    // year numbers drift slightly
    gsap.to('.t-year', {
      xPercent: -14, ease: 'none',
      scrollTrigger: { trigger: section, start: 'top top', end: 'bottom bottom', scrub: true }
    });
  }

  /* ============================================================
     11. PARALLAX ART + SECTION PROGRESS BAR
     ============================================================ */
  function parallaxArt() {
    $$('.gal__art span').forEach((el) => {
      gsap.fromTo(el, { yPercent: -8 }, {
        yPercent: 8, ease: 'none',
        scrollTrigger: { trigger: el.closest('.gal__item'), start: 'top bottom', end: 'bottom top', scrub: true }
      });
    });

    gsap.to('.contact__ghost', {
      yPercent: -22, xPercent: -4, ease: 'none',
      scrollTrigger: { trigger: '.contact', start: 'top bottom', end: 'bottom bottom', scrub: true }
    });
  }

  function progressBar() {
    const bar = $('#progressBar');
    gsap.to(bar, {
      width: '100%', ease: 'none',
      scrollTrigger: { start: 0, end: 'max', scrub: .3 }
    });
  }

  /* ============================================================
     12. NAV — sticky state, active section, mobile menu
     ============================================================ */
  let closeMenu = () => {};

  function nav() {
    const navEl = $('#nav');
    const links = $$('.nav__links a');
    const btn   = $('#navMenu');
    const list  = $('.nav__links');

    // sticky / condensed nav state — driven by scroll position so it fires
    // regardless of how the page is moved (wheel, Lenis, anchor jump)
    let stuck = false;
    const setStuck = (v) => {
      if (v === stuck) return;
      stuck = v;
      navEl.classList.toggle('is-stuck', v);
    };

    ScrollTrigger.create({
      start: 0, end: 'max',
      onUpdate: (self) => setStuck(self.scroll() > 80),
      onRefresh: (self) => setStuck(self.scroll() > 80)
    });

    $$('section[id]').forEach((sec) => {
      ScrollTrigger.create({
        trigger: sec, start: 'top 45%', end: 'bottom 45%',
        onToggle: (self) => {
          if (!self.isActive) return;
          links.forEach((a) => a.classList.toggle('is-active', a.getAttribute('href') === '#' + sec.id));
        }
      });
    });

    const open = () => {
      list.classList.add('is-open');
      btn.setAttribute('aria-expanded', 'true');
      lenis && lenis.stop();
      gsap.fromTo('.nav__links a', { y: 22, opacity: 0 }, { y: 0, opacity: 1, duration: .5, stagger: .07, ease: 'power3.out' });
    };
    const close = () => {
      list.classList.remove('is-open');
      btn.setAttribute('aria-expanded', 'false');
      lenis && lenis.start();
    };
    closeMenu = close;

    btn.addEventListener('click', () => {
      list.classList.contains('is-open') ? close() : open();
    });
    links.forEach((a) => a.addEventListener('click', close));
  }

  /* ============================================================
     13. FORM — validation + a small "confiscated" flourish
     ============================================================ */
  function form() {
    const formEl = $('#form');
    if (!formEl) return;

    const msg = $('#formMsg');
    const fields = $$('.field', formEl);

    fields.forEach((field) => {
      const input = $('input, textarea', field);
      if (!input) return;
      input.addEventListener('input', () => {
        field.classList.toggle('is-filled', input.value.trim().length > 0);
      });
      input.addEventListener('blur', () => {
        field.classList.toggle('is-filled', input.value.trim().length > 0);
      });
    });

    formEl.addEventListener('submit', (e) => {
      e.preventDefault();
      const data = Object.fromEntries(new FormData(formEl).entries());

      if (!data.name || !data.email || !data.message) {
        msg.classList.add('is-bad');
        msg.textContent = 'Every field. A man of routine dislikes gaps.';
        gsap.fromTo(formEl, { x: -8 }, { x: 0, duration: .5, ease: 'elastic.out(1.4,0.4)' });
        return;
      }
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(data.email)) {
        msg.classList.add('is-bad');
        msg.textContent = 'That address will not reach me.';
        return;
      }

      msg.classList.remove('is-bad');
      msg.textContent = 'Letter received. Killer Queen has already touched your inbox.';

      const btn = $('button[type="submit"]', formEl);
      gsap.timeline()
        .to(fields, { y: -12, opacity: .25, duration: .5, stagger: .06, ease: 'power3.out' })
        .to(btn, { scale: .94, duration: .25, yoyo: true, repeat: 1, ease: 'power2.inOut' })
        .fromTo(btn, { boxShadow: '0 0 0 0 rgba(255,77,157,.6)' },
                     { boxShadow: '0 0 0 26px rgba(255,77,157,0)', duration: .9, ease: 'power2.out' });

      // stage the confirmation, then reset the form
      setTimeout(() => {
        formEl.reset();
        fields.forEach((f) => f.classList.remove('is-filled'));
        gsap.to(fields, { y: 0, opacity: 1, duration: .6, stagger: .06, ease: 'power3.out' });
      }, 2000);
    });
  }

  /* ============================================================
     14. EXTRAS — loader→hero handoff, resize housekeeping
     ============================================================ */
  function boot() {
    initLenis();
    nav();
    marquee();
    timeline();
    progressBar();
    parallaxArt();
    reveals();
    nailBars();
    initScramble();
    heroParallax();
    initTilt();
    initCursor();
    form();

    const intro = preload();
    intro.eventCallback('onComplete', () => {
      heroIntro();
      ScrollTrigger.refresh();
    });

    // keep ScrollTrigger honest after fonts/images settle
    window.addEventListener('load', () => ScrollTrigger.refresh());
    if (document.fonts && document.fonts.ready) {
      document.fonts.ready.then(() => ScrollTrigger.refresh());
    }

    let rt = null;
    window.addEventListener('resize', () => {
      clearTimeout(rt);
      rt = setTimeout(() => {
        ScrollTrigger.refresh();
        if (lenis) lenis.resize();
      }, 220);
    });

    // keyboard looping easter egg
    window.addEventListener('keydown', (e) => {
      if (e.key.toLowerCase() !== 'b') return;
      document.body.animate(
        [{ filter: 'invert(0)' }, { filter: 'invert(1)' }, { filter: 'invert(0)' }],
        { duration: 420, easing: 'ease-in-out' }
      );
    });
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', boot);
  } else {
    boot();
  }
})();
