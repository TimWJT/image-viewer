// Appended to app.js only in a bench build (IMGV_BENCH_SCRIPT). Runs inside the
// real app, then hands the timings to Rust (bench_done), which writes them and quits.
(async () => {
  const shownAtWall = { v: 0 };
  const raf = () => new Promise((r) => requestAnimationFrame(r));
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
  const frameImg = () => document.querySelector('#frame > img:last-child, #frame > canvas:last-child');
  const stage = document.querySelector('#stage');
  const title = () => document.querySelector('#title-name').textContent;
  const stats = (a) => {
    const s = [...a].sort((x, y) => x - y);
    const p = (q) => s[Math.min(s.length - 1, Math.floor(q * s.length))];
    return { mean: +(s.reduce((x, y) => x + y, 0) / s.length).toFixed(1), p50: +p(0.5).toFixed(1), p95: +p(0.95).toFixed(1), max: +s[s.length - 1].toFixed(1) };
  };
  const visible = (prev) => {
    const im = frameImg();
    return im && im !== prev && im.isConnected && !stage.classList.contains('loading') && document.documentElement.hasAttribute('data-has-image');
  };
  async function waitShown(prev, name, timeout = 30000) {
    const t0 = performance.now();
    while (performance.now() - t0 < timeout) {
      if (visible(prev) && (!name || title() === name) && (frameImg().getAttribute('src') || frameImg().tagName === 'CANVAS')) { await raf(); await raf(); return performance.now(); }
      await raf();
    }
    return NaN;
  }
  const key = (k) => window.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true }));
  const res = {};
  try {
    await waitShown(null);
    res.shownWallMs = Date.now();
    res.firstShownPerfMs = +performance.now().toFixed(0);
    res.first = title();
    res.firstKind = frameImg().tagName === 'CANVAS' ? 'preview' : 'full';
    { const t0 = performance.now(); while (frameImg().tagName !== 'IMG' && performance.now() - t0 < 5000) await raf(); }
    res.fullShownPerfMs = +performance.now().toFixed(0);
    await sleep(1500);
    res.laterKind = frameImg().tagName === 'CANVAS' ? 'preview' : 'full';
    res.imgsOnStage = document.querySelectorAll('#frame > img, #frame > canvas').length;
    res.timeOrigin = Math.round(performance.timeOrigin);
    const nav = performance.getEntriesByType('navigation')[0];
    if (nav) res.nav = { responseEnd: Math.round(nav.responseEnd), dcl: Math.round(nav.domContentLoadedEventEnd) };
    res.firstAsset = performance.getEntriesByType('resource').filter((e) => /asset|imgv-/.test(e.name)).slice(0, 3)
      .map((e) => ({ f: decodeURIComponent(e.name).split(/[\\/]/).pop(), start: Math.round(e.startTime), dur: Math.round(e.duration) }));
    await sleep(2000);

    const steps = [];
    for (let i = 0; i < 5; i++) {
      const prev = frameImg(); const t0 = performance.now(); key('ArrowRight');
      steps.push((await waitShown(prev)) - t0);
      await sleep(1500);
    }
    res.stepPreloaded = stats(steps);

    { // flipping through briskly: a press every 200 ms; how long each image takes to appear
      const lat = [];
      for (let i = 0; i < 6; i++) {
        const prev = frameImg(); const t0 = performance.now(); key('ArrowRight');
        const target = title();
        const t1 = await waitShown(prev, target, 5000);
        lat.push(t1 - t0);
        const left = 200 - (performance.now() - t0);
        if (left > 0) await sleep(left);
      }
      res.pace200 = stats(lat);
    }
    await sleep(2000);
    { // holding the arrow key: 6 presses, 50 ms apart, until the last one is on screen
      const prev = frameImg(); const t0 = performance.now();
      for (let i = 0; i < 6; i++) { key('ArrowRight'); await sleep(50); }
      res.rapid6 = +((await waitShown(prev, title())) - t0).toFixed(0);
    }
    await sleep(2000);
    { // jump to an image far away (not preloaded)
      const prev = frameImg(); const t0 = performance.now(); key('Home'); await sleep(0); key('End');
      res.jumpCold = +((await waitShown(prev, title())) - t0).toFixed(0);
    }
    await sleep(2000);
    key('Home'); await waitShown(null, title()); await sleep(2000);
    { // three quick presses land on an image nothing preloaded: a truly cold load
      const prev = frameImg(); const t0 = performance.now();
      key('ArrowRight'); key('ArrowRight'); key('ArrowRight');
      res.coldStep = +((await waitShown(prev, title())) - t0).toFixed(0);
      res.coldName = title();
    }
    key('Home'); await waitShown(null, title()); await sleep(2000);

    const r = stage.getBoundingClientRect();
    const cx = r.left + r.width / 2, cy = r.top + r.height / 2;
    async function frames(n, fn) {
      const d = []; await raf(); let last = performance.now();
      for (let i = 0; i < n; i++) { fn(i); await raf(); const now = performance.now(); d.push(now - last); last = now; }
      return stats(d);
    }
    const wheel = (dy) => () => stage.dispatchEvent(new WheelEvent('wheel', { deltaY: dy, clientX: cx, clientY: cy, bubbles: true, cancelable: true }));
    res.zoomIn = await frames(60, wheel(-40));
    res.zoomLabel = document.querySelector('#zoomval').textContent;
    try {
      stage.dispatchEvent(new PointerEvent('pointerdown', { pointerId: 1, button: 0, buttons: 1, pointerType: 'mouse', isPrimary: true, clientX: cx, clientY: cy, bubbles: true }));
    } catch {}
    const before = document.querySelector('#frame').style.transform;
    res.pan = await frames(60, (i) => stage.dispatchEvent(new PointerEvent('pointermove', { pointerId: 1, buttons: 1, pointerType: 'mouse', isPrimary: true, clientX: cx - i * 10, clientY: cy - i * 5, bubbles: true })));
    res.panMoved = document.querySelector('#frame').style.transform !== before;
    stage.dispatchEvent(new PointerEvent('pointerup', { pointerId: 1, pointerType: 'mouse', bubbles: true }));
    res.zoomOut = await frames(60, wheel(40));
    key('0'); await sleep(500);
    key('d'); await sleep(500);
    res.zoomInDark = await frames(60, wheel(-40));
    res.panDarkFrames = await frames(30, wheel(0));
    key('d'); key('0'); await sleep(300);
    res.requests = performance.getEntriesByType('resource').filter((e) => /asset|imgv-/.test(e.name)).slice(0, 12)
      .map((e) => `${/imgv-/.test(e.name) ? 'fast' : 'asset'}:${decodeURIComponent(e.name).split(/[\\/]/).pop()}:${Math.round(e.duration)}ms:${e.responseStatus ?? '?'}:${e.transferSize ?? '?'}`);
    res.dbg = (window.__dbg || []).slice(0, 8);
    const mem = performance.memory;
    if (mem) res.jsHeapMB = +(mem.usedJSHeapSize / 1048576).toFixed(0);
  } catch (e) {
    res.error = String(e && e.stack || e);
  }
  window.__TAURI_INTERNALS__.invoke('bench_done', { result: JSON.stringify(res) });
})();
