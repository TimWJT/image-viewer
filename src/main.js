import { invoke, convertFileSrc } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { WebviewWindow } from '@tauri-apps/api/webviewWindow';
import {
  baseName, dirName, extOf, compareNames, isImageName, mayHaveAlpha, formatName, sortImages, indexOfPath,
  stepIndex, neighbourIndexes, clampScale, rotatedSize, fitScale, stepScale, wheelFactor,
  zoomAround, clampOffset, renderingFor, percentLabel, normaliseRotation, orientationTransform,
  DARK_MODES, DARK_DEFAULTS, clampStrength, darkFilter, darkPixelTransform, darkCopyName,
  formatBytes, megapixels, snapPx, canvasFits, needsDesktopDecoder, splitName, nameProblem,
} from './logic.js';

const root = document.documentElement;
const $ = (s) => document.querySelector(s);
const IS_TAURI = typeof window !== 'undefined' && !!window.__TAURI_INTERNALS__;
const IS_WINDOWS = /win/i.test(`${navigator.userAgent || ''} ${navigator.platform || ''}`);
const IS_MAC = /mac/i.test(`${navigator.userAgent || ''} ${navigator.platform || ''}`);
// Where a deleted image goes, in the words the system uses.
const TRASH = IS_WINDOWS ? 'Recycle Bin' : 'Trash';
// Putting a file back from the bin is only possible on Windows.
const CAN_UNDO_DELETE = IS_TAURI && IS_WINDOWS;
root.toggleAttribute('data-desktop', IS_TAURI);
root.toggleAttribute('data-windows', IS_TAURI && IS_WINDOWS);

const els = {
  stage: $('#stage'),
  frame: $('#frame'),
  empty: $('#empty'),
  error: $('#error'),
  errorText: $('#error-text'),
  titleName: $('#title-name'),
  titlePos: $('#title-pos'),
  zoomval: $('#zoomval'),
  fit: $('#btn-fit'),
  dark: $('#btn-dark'),
  darkOptions: $('#btn-dark-options'),
  darkPanel: $('#dark-panel'),
  darkMode: $('#dark-mode'),
  darkModeHint: $('#dark-mode-hint'),
  darkStrength: $('#dark-strength'),
  darkStrengthVal: $('#dark-strength-val'),
  info: $('#info'),
  infoBtn: $('#btn-info'),
  infoList: $('#info-list'),
  help: $('#help'),
  drop: $('#drop'),
  toast: $('#toast'),
  fileInput: $('#file-input'),
  more: $('#btn-more'),
  menu: $('#file-menu'),
  rename: $('#rename'),
  renameForm: $('#rename-form'),
  renameInput: $('#rename-input'),
  renameExt: $('#rename-ext'),
  renameError: $('#rename-error'),
  renameOk: $('#rename-ok'),
};

/* ---------- storage (every access guarded: storage can be blocked) ---------- */
function makeStore(area) {
  return {
    get(k, d) {
      try { const v = window[area].getItem('imgv.' + k); return v === null ? d : JSON.parse(v); }
      catch { return d; }
    },
    set(k, v) { try { window[area].setItem('imgv.' + k, JSON.stringify(v)); } catch {} },
  };
}
const session = makeStore('sessionStorage');
const prefs = makeStore('localStorage');

/* ---------- toast ---------- */
let toastTimer = 0;
/** A short message; `action` ({ label, run }) adds a button such as Undo and keeps it up longer. */
function toast(msg, action) {
  const text = document.createElement('span');
  text.textContent = msg;
  const parts = [text];
  if (action) {
    const b = document.createElement('button');
    b.type = 'button';
    b.textContent = action.label;
    b.addEventListener('click', () => { els.toast.classList.remove('on'); action.run(); });
    parts.push(b);
  }
  els.toast.replaceChildren(...parts);
  els.toast.classList.toggle('has-action', !!action);
  els.toast.classList.add('on');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => els.toast.classList.remove('on'), action ? 7000 : 2200);
}

/* ---------- the list of images (the folder) ---------- */
// Desktop entries are { path, name }; browser entries are { file, name, url }.
let list = [];
let index = -1;
let listToken = 0;

function srcOf(entry) {
  if (entry.path) return convertFileSrc(entry.path, 'asset');
  if (entry.file && !entry.url) entry.url = URL.createObjectURL(entry.file);
  return entry.url;
}

function setList(entries, at) {
  for (const old of list) {
    if (old.url && old.file && !entries.includes(old)) URL.revokeObjectURL(old.url);
  }
  list = entries;
  index = at;
}

/* ---------- decoded image cache with neighbour preloading ---------- */
const CACHE_MAX = 5;
const cache = new Map(); // src -> Promise<HTMLImageElement>
const cacheReady = new Set(); // srcs in `cache` that have finished loading

/** startup.js's early load of the launch image, if it is for `src` (once). */
function adoptEarlyImage(src) {
  const early = window.__imgvEarly;
  window.__imgvEarly = null;
  return early && early.src === src ? early : null;
}

function loadImage(src) {
  let p = cache.get(src);
  if (p) {
    cache.delete(src);
    cache.set(src, p); // most recently used goes last
    return p;
  }
  p = new Promise((resolve, reject) => {
    // The image the app was opened with may already be on its way (startup.js).
    const early = adoptEarlyImage(src);
    const img = early || new Image();
    img.decoding = 'async';
    img.draggable = false;
    img.alt = '';
    // asset.localhost is another origin; CORS keeps canvas export untainted.
    if (IS_TAURI && !early) img.crossOrigin = 'anonymous';
    img.onload = () => {
      // Decode off the main thread first so the swap paints in one frame, but
      // never wait on it for long: a backgrounded page may defer decode().
      const decoded = img.decode ? img.decode().catch(() => {}) : Promise.resolve();
      Promise.race([decoded, new Promise((r) => setTimeout(r, 250))]).then(() => {
        if (cache.get(src) === p) cacheReady.add(src);
        resolve(img);
      });
    };
    img.onerror = () => reject(new Error('decode failed'));
    if (!early) img.src = src;
    // Already settled: decode() tells a loaded image from a broken one.
    else if (early.complete) early.decode().then(img.onload, img.onerror);
  });
  p.catch(() => cache.delete(src));
  cache.set(src, p);
  while (cache.size > CACHE_MAX) uncache(cache.keys().next().value);
  return p;
}

// The way the user last stepped: holding an arrow key, the image after next
// is preloaded too, so a slow decode can keep up.
let lastDir = 1;

function uncache(src) {
  cache.delete(src);
  cacheReady.delete(src);
}

function preloadNeighbours() {
  const want = neighbourIndexes(list.length, index, 1);
  if (list.length > 3) want.push((index + 2 * lastDir + list.length) % list.length);
  for (const i of want) {
    loadImage(srcOf(list[i])).catch(() => {});
  }
}

/* ---------- quick previews of big photos (desktop) ---------- */
// A big JPEG takes the page 100–350 ms to decode, and a TIFF or HEIC is
// converted in Rust first. Rust hands over a small copy far sooner
// (preview_image in main.rs): for a JPEG the one stored inside it, for a TIFF
// or HEIC a window-sized one (Windows only). It shows at once, and the full
// image replaces it as soon as that is ready, for zooming in and for copies.
const PREVIEW_MAX = 12;
const previews = new Map(); // path -> Promise<{ img: <canvas>, w, h } | null>

function canPreview(entry) {
  if (!IS_TAURI || !entry?.path) return false;
  const ext = extOf(entry.name);
  return ext === 'jpg' || ext === 'jpeg' || (IS_WINDOWS && needsDesktopDecoder(entry.name));
}

function loadPreview(entry) {
  const key = entry.path;
  let p = previews.get(key);
  if (p) return p;
  const early = window.__imgvEarlyPreview;
  window.__imgvEarlyPreview = null;
  if (early && early.path === key) {
    previews.set(key, early.p);
    return early.p;
  }
  // Sized for the window as it is; a bigger window shows it slightly soft
  // until the full image arrives a moment later.
  const r = dpr();
  const v = viewSize();
  p = invoke('preview_image', {
    path: key,
    maxW: Math.round(Math.max(320, v.w - 2 * FIT_PAD) * r),
    maxH: Math.round(Math.max(240, v.h - 2 * FIT_PAD) * r),
  }).then(window.__imgvPreview, () => null);
  previews.set(key, p);
  while (previews.size > PREVIEW_MAX) {
    const [k, old] = previews.entries().next().value;
    previews.delete(k);
  }
  return p;
}

/* ---------- view state ---------- */
let img = null;       // the <img> on stage
let natW = 0;
let natH = 0;
let scale = 1;
let ox = 0;           // top-left of the rotated image box, in stage pixels
let oy = 0;
let fitMode = true;
let rotation = 0;
let flipH = false;
let flipV = false;

const FIT_PAD = 12;

function viewSize() {
  return { w: els.stage.clientWidth, h: els.stage.clientHeight };
}

// Screen pixels per CSS pixel. `scale` counts screen pixels per image pixel, so
// 100% is one to one even on a display scaled to 125% or 150%, the way other
// viewers do it; a screenshot at 100% is then pin-sharp instead of blown up.
function dpr() {
  return window.devicePixelRatio > 0 ? window.devicePixelRatio : 1;
}

/** The rotated image's size in CSS pixels at 100%. */
function boxSize() {
  const { w, h } = rotatedSize(natW, natH, rotation);
  const r = dpr();
  return { w: w / r, h: h / r };
}

function currentFitScale() {
  const { w, h } = boxSize();
  const v = viewSize();
  // A vector image stays sharp at any size, so it may grow to fill the window.
  const vector = extOf(list[index]?.name || '') === 'svg';
  return fitScale(w, h, v.w, v.h, { pad: FIT_PAD, upscale: vector });
}

function layout() {
  if (!img) return;
  const { w, h } = boxSize();
  const v = viewSize();
  const dw = w * scale;
  const dh = h * scale;
  ox = clampOffset(ox, dw, v.w);
  oy = clampOffset(oy, dh, v.h);
  const r = dpr();
  const f = els.frame.style;
  f.width = dw + 'px';
  f.height = dh + 'px';
  f.transform = `translate(${snapPx(ox, r)}px, ${snapPx(oy, r)}px)`;
  const s = img.style;
  s.width = (natW / r) * scale + 'px';
  s.height = (natH / r) * scale + 'px';
  s.transform = orientationTransform(rotation, flipH, flipV);
  s.imageRendering = renderingFor(scale);
  els.zoomval.textContent = percentLabel(scale);
  els.fit.setAttribute('aria-pressed', String(fitMode));
  els.stage.classList.toggle('pannable', dw > v.w + 0.5 || dh > v.h + 0.5);
}

function fitToWindow() {
  fitMode = true;
  scale = currentFitScale();
  const { w, h } = boxSize();
  const v = viewSize();
  ox = (v.w - w * scale) / 2;
  oy = (v.h - h * scale) / 2;
  layout();
}

function stageCentre() {
  const v = viewSize();
  return { x: v.w / 2, y: v.h / 2 };
}

function zoomAt(next, px, py) {
  if (!img) return;
  next = clampScale(next);
  const p = zoomAround(ox, oy, scale, next, px, py);
  scale = next;
  ox = p.x;
  oy = p.y;
  fitMode = false;
  layout();
}

// Short eased animation for button/key zooms; wheel and pinch apply directly.
let tweenRaf = 0;
let tweenTarget = 0; // where a running animation is heading, so repeated + presses add up
function zoomAnimated(target, px, py, then) {
  if (!img) return;
  cancelAnimationFrame(tweenRaf);
  tweenTarget = clampScale(target);
  if (px === undefined) ({ x: px, y: py } = stageCentre());
  const from = scale;
  const to = clampScale(target);
  const start = performance.now();
  const reduce = matchMedia('(prefers-reduced-motion: reduce)').matches;
  const dur = reduce ? 0 : 140;
  const step = (t) => {
    const k = dur ? Math.min(1, (t - start) / dur) : 1;
    const e = 1 - Math.pow(1 - k, 3);
    zoomAt(from * Math.pow(to / from, e), px, py);
    if (k < 1) tweenRaf = requestAnimationFrame(step);
    else { tweenTarget = 0; if (then) then(); }
  };
  tweenRaf = requestAnimationFrame(step);
}

function zoomStep(dir) {
  zoomAnimated(stepScale(tweenTarget || scale, dir));
}

function actualSize(px, py) {
  zoomAnimated(1, px, py);
}

function animateFit() {
  if (!img) return;
  const target = currentFitScale();
  const { w, h } = boxSize();
  const v = viewSize();
  // Zoom about the point that ends up centred, so the image glides into place.
  const k = target / scale;
  const cx = Math.abs(1 - k) < 1e-6 ? v.w / 2 : (((v.w - w * target) / 2) - ox * k) / (1 - k);
  const cy = Math.abs(1 - k) < 1e-6 ? v.h / 2 : (((v.h - h * target) / 2) - oy * k) / (1 - k);
  zoomAnimated(target, cx, cy, fitToWindow);
}

/* ---------- orientation ---------- */
function rotate(dir) {
  if (!img) return;
  rotation = normaliseRotation(rotation + 90 * dir);
  if (fitMode) fitToWindow(); else layout();
}

function flip(horizontal) {
  if (!img) return;
  if (horizontal) flipH = !flipH; else flipV = !flipV;
  layout();
}

/* ---------- showing an image ---------- */
let showToken = 0;

// A big file can take a moment. Past a short delay the old image fades and a
// spinner shows, so the title never names one image while showing another.
let loadingTimer = 0;
function setLoading(on) {
  clearTimeout(loadingTimer);
  if (on) loadingTimer = setTimeout(() => els.stage.classList.add('loading'), 150);
  else els.stage.classList.remove('loading');
}

function showEmpty() {
  setLoading(false);
  if (img) { img.remove(); img = null; }
  els.frame.style.width = els.frame.style.height = '0px';
  els.empty.hidden = false;
  els.error.hidden = true;
  root.removeAttribute('data-has-image');
}

function errorMessage(name) {
  const fmt = formatName(name);
  if (needsDesktopDecoder(name) && !IS_TAURI) {
    return `A browser can't show ${fmt} images. The desktop app can.`;
  }
  if (IS_TAURI && IS_WINDOWS && /^hei[cf]$/.test(extOf(name))) {
    return `${name} could not be read. If no ${fmt} photo opens, install "HEIF Image Extensions" ` +
      `and "HEVC Video Extensions" from the Microsoft Store, then try again.`;
  }
  return `${name} could not be read. It may be damaged, moved, or not really a ${fmt}.`;
}

function showError(entry) {
  if (img) { img.remove(); img = null; }
  els.frame.style.width = els.frame.style.height = '0px';
  els.empty.hidden = true;
  els.error.hidden = false;
  els.errorText.textContent = errorMessage(entry.name);
  root.removeAttribute('data-has-image');
}

// While a preview is on stage: the full image on its way (copies wait for it).
let fullPending = null;

/** Settles once the full image is on stage (at once unless a preview is
 *  showing); rejects if the user moved on to another image meanwhile. */
function fullImage() {
  if (!fullPending) return Promise.resolve();
  const entry = list[index];
  return fullPending.then(() => {
    if (list[index] !== entry) throw new Error('moved on');
  });
}

/** Put `el` on stage as the image of `entry`, `w` × `h` pixels, fitted. */
function place(entry, el, w, h) {
  fullPending = null;
  // A cached element may still be on stage (same image twice); reuse it as is.
  if (img && img !== el) img.remove();
  img = el;
  natW = w;
  natH = h;
  if (!natW || !natH) {
    // An SVG with no width/height of its own: show it at a sensible size.
    natW = natH = 1024;
  }
  rotation = 0;
  flipH = flipV = false;
  els.frame.classList.toggle('alpha', mayHaveAlpha(entry.name));
  if (img.parentNode !== els.frame) els.frame.appendChild(img);
  els.empty.hidden = true;
  els.error.hidden = true;
  root.setAttribute('data-has-image', '');
  fitToWindow();
  updateInfo();
}

/** Replace the preview on stage with the full image, keeping zoom and turns. */
function swapIn(full) {
  const preview = img;
  fullPending = null;
  img = full;
  const sizeChanged = full.naturalWidth && (full.naturalWidth !== natW || full.naturalHeight !== natH);
  if (sizeChanged) { natW = full.naturalWidth; natH = full.naturalHeight; }
  els.frame.appendChild(full); // on top of the preview, same place
  if (fitMode) fitToWindow(); else layout();
  if (sizeChanged) updateInfo();
  // Drop the preview once the full image has painted, so nothing blinks.
  requestAnimationFrame(() => requestAnimationFrame(() => { if (img !== preview) preview.remove(); }));
}

async function show(i) {
  const entry = list[i];
  if (!entry) { showEmpty(); return; }
  index = i;
  const token = ++showToken;
  updateTitle();
  setLoading(true);
  const src = srcOf(entry);
  const full = loadImage(src);

  // Not preloaded: a big TIFF or HEIC shows its quick preview, unless
  // the full image happens to be ready first.
  if (!cacheReady.has(src) && canPreview(entry)) {
    const fullDone = full.then(() => null, () => null);
    const pv = await Promise.race([fullDone, loadPreview(entry).then((p) => p || fullDone)]);
    if (token !== showToken) return;
    if (pv) {
      setLoading(false);
      place(entry, pv.img, pv.w, pv.h);
      fullPending = full;
      // If the page cannot decode it after all, the preview stays and copies
      // say they failed (fullPending rejects) rather than copy the preview.
      full.then((el) => {
        if (token === showToken && img === pv.img) swapIn(el);
      }, () => {}).finally(() => { if (token === showToken) preloadNeighbours(); });
      return;
    }
  }

  let next;
  try {
    next = await full;
  } catch {
    if (token === showToken) { setLoading(false); showError(entry); updateInfo(); }
    return;
  }
  if (token !== showToken) return;
  setLoading(false);
  place(entry, next, next.naturalWidth, next.naturalHeight);
  preloadNeighbours();
}

function updateTitle() {
  const entry = list[index];
  const name = entry ? entry.name : '';
  els.titleName.textContent = name;
  els.titlePos.textContent = list.length > 1 ? `${index + 1} of ${list.length}` : '';
  root.toggleAttribute('data-many', list.length > 1);
  const title = name ? `${name} — Image Viewer` : 'Image Viewer';
  document.title = title;
  if (IS_TAURI) getCurrentWindow().setTitle(title).catch(() => {});
}

function go(dir) {
  if (list.length < 2) return;
  lastDir = dir > 0 ? 1 : -1;
  const { index: next, wrapped } = stepIndex(list.length, index, dir);
  if (wrapped) toast(dir > 0 ? 'Back to the first image' : 'Jumped to the last image');
  show(next);
}

function goTo(i) {
  if (list.length && i !== index) show(Math.max(0, Math.min(list.length - 1, i)));
}

/* ---------- opening ---------- */
async function openPath(path) {
  const token = ++listToken;
  const entry = { path, name: baseName(path) };
  setList([entry], 0);
  const shown = show(0);
  try {
    const siblings = sortImages(await invoke('sibling_images', { path }));
    if (token !== listToken) return;
    const at = indexOfPath(siblings, path);
    if (at >= 0) {
      // Keep the entry object already on screen, so nothing reloads.
      const entries = siblings.map((p, i) => (i === at ? entry : { path: p, name: baseName(p) }));
      list = entries;
      index = at;
      updateTitle();
      await shown;
      if (token === listToken) preloadNeighbours();
    }
  } catch { /* folder unreadable: the single image still shows */ }
}

/** Browser build: files from the picker or a drop. Several files form the list. */
function openFiles(files) {
  const images = [...files].filter((f) => isImageName(f.name) || /^image\//.test(f.type));
  if (!images.length) { toast('That is not an image this app can open'); return; }
  ++listToken;
  const entries = images
    .map((file) => ({ file, name: file.name }))
    .sort((a, b) => compareNames(a.name, b.name));
  const first = images[0].name;
  setList(entries, Math.max(0, entries.findIndex((e) => e.name === first)));
  show(index);
}

async function openViaPicker() {
  if (IS_TAURI) {
    try {
      const path = await invoke('pick_image');
      if (path) await openPath(path);
    } catch { toast('Could not open that file'); }
    return;
  }
  els.fileInput.click();
}

async function openInNewWindow() {
  if (!IS_TAURI) { openViaPicker(); return; }
  let path;
  try { path = await invoke('pick_image'); } catch { toast('Could not open that file'); return; }
  if (!path) return;
  try {
    const label = 'doc-' + Date.now().toString(36) + Math.floor(Math.random() * 1000);
    const w = new WebviewWindow(label, {
      url: 'index.html?file=' + encodeURIComponent(path),
      title: baseName(path) + ' — Image Viewer',
      width: 1200,
      height: 820,
      dragDropEnabled: true,
      zoomHotkeysEnabled: IS_WINDOWS,
    });
    await new Promise((resolve, reject) => {
      w.once('tauri://created', resolve);
      w.once('tauri://error', reject);
      setTimeout(resolve, 3000);
    });
  } catch {
    toast('Could not open a new window');
    await openPath(path);
  }
}

/* ---------- image dark mode ---------- */
const MODE_HINTS = {
  invert: 'Flips light and dark, keeps colours. Best for screenshots and documents.',
  dim: 'Turns the brightness down. Best for photos.',
};

const dark = {
  on: session.get('darkOn', false) === true,
  mode: DARK_MODES.includes(prefs.get('darkMode', 'invert')) ? prefs.get('darkMode', 'invert') : 'invert',
  strength: {
    invert: clampStrength(prefs.get('strength.invert', DARK_DEFAULTS.invert), DARK_DEFAULTS.invert),
    dim: clampStrength(prefs.get('strength.dim', DARK_DEFAULTS.dim), DARK_DEFAULTS.dim),
  },
};

function applyDark() {
  root.setAttribute('data-dark-image', dark.on ? 'on' : 'off');
  root.style.setProperty('--image-filter', darkFilter(dark.mode, dark.strength[dark.mode], dark.on));
  els.dark.setAttribute('aria-pressed', String(dark.on));
  els.dark.title = dark.on ? 'Turn dark mode off (D)' : 'Turn dark mode on (D)';
  for (const b of els.darkMode.querySelectorAll('button')) {
    b.setAttribute('aria-checked', String(b.dataset.val === dark.mode));
  }
  els.darkModeHint.textContent = MODE_HINTS[dark.mode];
  els.darkStrength.value = String(dark.strength[dark.mode]);
  els.darkStrengthVal.textContent = dark.strength[dark.mode] + '%';
  session.set('darkOn', dark.on);
  prefs.set('darkMode', dark.mode);
  prefs.set('strength.' + dark.mode, dark.strength[dark.mode]);
}

function toggleDark() {
  dark.on = !dark.on;
  applyDark();
}

function setDarkMode(mode, announce) {
  dark.mode = mode;
  dark.on = true;
  applyDark();
  if (announce) toast(mode === 'dim' ? 'Dark mode: dimming' : 'Dark mode: smart invert');
}

function nudgeStrength(delta) {
  dark.strength[dark.mode] = clampStrength(dark.strength[dark.mode] + delta);
  dark.on = true;
  applyDark();
  toast(`Dark mode strength ${dark.strength[dark.mode]}%`);
}

function darkPanelOpen() { return !els.darkPanel.hidden; }

function toggleDarkPanel(force) {
  const open = force ?? !darkPanelOpen();
  els.darkPanel.hidden = !open;
  els.darkOptions.setAttribute('aria-expanded', String(open));
  if (open) {
    closeMenu();
    const r = $('#dark-group').getBoundingClientRect();
    const w = els.darkPanel.offsetWidth;
    els.darkPanel.style.left = Math.max(8, Math.min(window.innerWidth - w - 8, r.right - w)) + 'px';
    els.darkPanel.style.top = r.bottom + 6 + 'px';
  }
}

/* ---------- canvas export (copy, save dark copy) ---------- */
class TooBig extends Error {}
const TOO_BIG = 'This image is too large to copy or save as a copy';

/** A GIF may be animated; a copy keeps only the frame on screen. */
function stillNote(entry) {
  return extOf(entry?.name || '') === 'gif' ? ' (as a still image)' : '';
}
function canvasFilterWorks(ctx) {
  if (!('filter' in ctx)) return false;
  ctx.filter = 'invert(1)';
  const ok = ctx.filter === 'invert(1)';
  ctx.filter = 'none';
  return ok;
}

/** What is on screen (orientation + optionally the dark filter) at full resolution. */
function renderCanvas(withDark) {
  const { w, h } = rotatedSize(natW, natH, rotation);
  if (!canvasFits(w, h)) throw new TooBig();
  const canvas = document.createElement('canvas');
  canvas.width = w;
  canvas.height = h;
  const ctx = canvas.getContext('2d');
  const filter = withDark ? darkFilter(dark.mode, dark.strength[dark.mode], true) : 'none';
  const native = filter !== 'none' && canvasFilterWorks(ctx);
  if (native) ctx.filter = filter;
  ctx.translate(w / 2, h / 2);
  ctx.rotate((rotation * Math.PI) / 180);
  ctx.scale(flipH ? -1 : 1, flipV ? -1 : 1);
  ctx.drawImage(img, -natW / 2, -natH / 2, natW, natH);
  if (filter !== 'none' && !native) {
    // WebKit has no canvas filter: apply the same maths per pixel.
    const data = ctx.getImageData(0, 0, w, h);
    darkPixelTransform(dark.mode, dark.strength[dark.mode])(data.data);
    ctx.putImageData(data, 0, 0);
  }
  return canvas;
}

function canvasBlob(canvas) {
  return new Promise((resolve, reject) => {
    canvas.toBlob((b) => (b ? resolve(b) : reject(new Error('encode failed'))), 'image/png');
  });
}

async function copyImage() {
  if (!img) return;
  try {
    // Clipboard writes must start inside the click, so a full image still
    // on its way (a preview is showing) goes in as a promise.
    const blob = fullPending
      ? fullImage().then(() => canvasBlob(renderCanvas(dark.on)))
      : canvasBlob(renderCanvas(dark.on));
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': blob })]);
    toast((dark.on ? 'Copied the dark version' : 'Copied image') + stillNote(list[index]));
  } catch (e) {
    toast(e instanceof TooBig ? TOO_BIG : 'Could not copy the image');
  }
}

let saving = false;
async function saveDarkCopy() {
  if (!img || saving) return;
  const entry = list[index];
  saving = true;
  try {
    await fullImage();
    const blob = await canvasBlob(renderCanvas(true));
    if (IS_TAURI && entry.path) {
      const bytes = new Uint8Array(await blob.arrayBuffer());
      const saved = await invoke('save_dark_copy', bytes, {
        headers: { 'x-path': encodeURIComponent(entry.path) },
      });
      toast(`Saved ${baseName(saved)}${stillNote(entry)}`);
      refreshFolder();
    } else {
      const a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = darkCopyName(entry.name);
      document.body.appendChild(a);
      a.click();
      a.remove();
      setTimeout(() => URL.revokeObjectURL(a.href), 4000);
      toast(`Downloaded ${a.download}`);
    }
  } catch (e) {
    toast(e instanceof TooBig ? TOO_BIG : 'Could not save the dark copy');
  } finally {
    saving = false;
  }
}

// New screenshots saved while the viewer sat in the background show up in
// next / previous as soon as the window is used again.
let lastRefresh = 0;
window.addEventListener('focus', () => {
  if (Date.now() - lastRefresh < 1000) return;
  lastRefresh = Date.now();
  refreshFolder();
});

/** Re-read the folder (after saving, or on return), keeping the current image where it is. */
async function refreshFolder() {
  const entry = list[index];
  if (!entry?.path) return;
  try {
    const siblings = sortImages(await invoke('sibling_images', { path: entry.path }));
    const at = indexOfPath(siblings, entry.path);
    if (at < 0 || list[index] !== entry) return;
    list = siblings.map((p, i) => (i === at ? entry : { path: p, name: baseName(p) }));
    index = at;
    updateTitle();
    updateInfo();
  } catch {}
}

/* ---------- file actions: delete, rename, show in folder, open with, copy path ---------- */
// Desktop only: they act on the file on disk, so a pasted or browser image
// (no path) cannot use them.
function currentFile() {
  const entry = list[index];
  return IS_TAURI && img && entry?.path ? entry : null;
}

/** Take `entry` out of the list and show its neighbour (the next one, or the new last). */
function removeFromList(entry) {
  const at = list.indexOf(entry);
  if (at < 0) return;
  uncache(srcOf(entry));
  previews.delete(entry.path);
  list = list.filter((e) => e !== entry);
  if (!list.length) {
    index = -1;
    showEmpty();
    updateTitle();
    updateInfo();
    return;
  }
  show(Math.min(at, list.length - 1));
}

let deleting = false;
async function deleteCurrent() {
  const entry = currentFile();
  if (!entry || deleting) return;
  deleting = true;
  try {
    await invoke('delete_image', { path: entry.path });
  } catch {
    toast(`Could not move ${entry.name} to the ${TRASH}`);
    return;
  } finally {
    deleting = false;
  }
  removeFromList(entry);
  if (CAN_UNDO_DELETE) deleted.push(entry);
  toast(`Moved ${entry.name} to the ${TRASH}`,
    CAN_UNDO_DELETE ? { label: 'Undo', run: undoDelete } : null);
}

// Every image deleted in this window, newest last: Undo (or Ctrl+Z) puts
// them back one at a time, not just the latest.
const deleted = [];
let undoing = false;
async function undoDelete() {
  const entry = deleted.at(-1);
  if (!entry || undoing) return;
  undoing = true;
  try {
    await invoke('restore_image', { path: entry.path });
  } catch (e) {
    deleted.pop(); // gone from the bin (emptied, or restored elsewhere)
    toast(`Could not put ${entry.name} back: ${e}`);
    return;
  } finally {
    undoing = false;
  }
  deleted.pop();
  await openPath(entry.path);
  toast(`Put back ${entry.name}`,
    deleted.length ? { label: `Undo (${deleted.length} more)`, run: undoDelete } : null);
}

/* rename dialog */
let renaming = null;
function renameOpen() { return !els.rename.hidden; }

function openRename() {
  const entry = currentFile();
  if (!entry) return;
  closeMenu();
  renaming = entry;
  const { stem, ext } = splitName(entry.name);
  els.renameInput.value = stem;
  els.renameExt.textContent = ext;
  els.renameError.textContent = '';
  els.rename.hidden = false;
  els.renameInput.focus();
  els.renameInput.select();
}

function closeRename() {
  els.rename.hidden = true;
  renaming = null;
  els.stage.focus({ preventScroll: true });
}

async function submitRename() {
  const entry = renaming;
  if (!entry) return;
  const stem = els.renameInput.value;
  const problem = nameProblem(stem);
  if (problem) { els.renameError.textContent = problem; return; }
  const newName = stem + els.renameExt.textContent;
  if (newName === entry.name) { closeRename(); return; }
  els.renameOk.disabled = true;
  try {
    const newPath = await invoke('rename_image', { path: entry.path, newName });
    // Same image, new name: update the entry in place so nothing reloads.
    uncache(srcOf(entry));
    previews.delete(entry.path);
    entry.path = newPath;
    entry.name = baseName(newPath);
    closeRename();
    updateTitle();
    updateInfo();
    refreshFolder(); // re-sort: the new name may belong elsewhere in the folder
    toast(`Renamed to ${entry.name}`);
  } catch (e) {
    els.renameError.textContent = String(e);
  } finally {
    els.renameOk.disabled = false;
  }
}

async function showInFolder() {
  const entry = currentFile();
  if (!entry) return;
  try { await invoke('show_in_folder', { path: entry.path }); } catch { toast('Could not open the folder'); }
}

async function openWithOther() {
  const entry = currentFile();
  if (!entry || !IS_WINDOWS) return;
  try { await invoke('open_with', { path: entry.path }); } catch { toast('Could not show the list of apps'); }
}

async function copyPath() {
  const entry = currentFile();
  if (!entry) {
    if (img) toast(IS_TAURI ? 'A pasted image has no file path' : 'Copying the file path needs the desktop app');
    return;
  }
  try {
    await navigator.clipboard.writeText(entry.path);
    toast('Copied the file path');
  } catch { toast('Could not copy the file path'); }
}

/* the menu: toolbar … button, or right-click on the image */
function menuOpen() { return !els.menu.hidden; }
function menuItems() { return [...els.menu.querySelectorAll('button:not(:disabled)')].filter((b) => b.offsetParent); }

function openMenu(x, y, fromKeyboard) {
  if (!img) return;
  toggleDarkPanel(false);
  const hasPath = !!currentFile();
  for (const b of els.menu.querySelectorAll('[data-needs-path]')) b.disabled = !hasPath;
  els.menu.hidden = false;
  els.more.setAttribute('aria-expanded', 'true');
  const w = els.menu.offsetWidth;
  const h = els.menu.offsetHeight;
  els.menu.style.left = Math.max(8, Math.min(window.innerWidth - w - 8, x)) + 'px';
  els.menu.style.top = Math.max(8, Math.min(window.innerHeight - h - 8, y)) + 'px';
  if (fromKeyboard) menuItems()[0]?.focus();
}

function openMenuFromButton(fromKeyboard) {
  if (!img) return;
  const r = els.more.getBoundingClientRect();
  els.menu.hidden = false; // measure
  openMenu(r.right - els.menu.offsetWidth, r.bottom + 6, fromKeyboard);
}

function closeMenu() {
  if (!menuOpen()) return;
  els.menu.hidden = true;
  els.more.setAttribute('aria-expanded', 'false');
}

const MENU_ACTIONS = {
  'copy': () => copyImage(),
  'copy-path': copyPath,
  'rename': openRename,
  'show': showInFolder,
  'open-with': openWithOther,
  'delete': deleteCurrent,
  'update': () => checkForUpdate(false),
  'auto-update': () => setAutoUpdate(!prefs.get('autoUpdate', false)),
};

/* ---------- updates ---------- */
// The app only goes online for this: when the user picks "Check for updates",
// or at start once they turned "Check for updates at start" on (off by default).
let updateBusy = false;

async function checkForUpdate(quiet) {
  if (!IS_TAURI || updateBusy) return;
  updateBusy = true;
  if (!quiet) toast('Checking for updates…');
  try {
    const version = await invoke('check_update');
    if (version) {
      toast(`Version ${version} is out`, { label: 'Install and restart', run: installUpdate });
    } else if (!quiet) {
      toast('You have the latest version');
    }
  } catch {
    if (!quiet) toast('Could not check for updates. Are you online?');
  } finally {
    updateBusy = false;
  }
}

async function installUpdate() {
  toast('Downloading the update…');
  try {
    await invoke('install_update'); // restarts the app when done
  } catch {
    toast('Could not install the update', { label: 'Try again', run: () => checkForUpdate(false) });
  }
}

function setAutoUpdate(on) {
  prefs.set('autoUpdate', on);
  showAutoUpdate();
  toast(on ? 'Will check for updates each time the app starts' : 'Will only check for updates when you ask');
}

function showAutoUpdate() {
  const on = prefs.get('autoUpdate', false) === true;
  $('#auto-update-state').textContent = on ? 'On' : 'Off';
  $('[data-act="auto-update"]').setAttribute('aria-checked', String(on));
}
showAutoUpdate();

/* ---------- details panel ---------- */
let infoToken = 0;

function infoOpen() { return !els.info.hidden; }

function toggleInfo(force) {
  const open = force ?? !infoOpen();
  els.info.hidden = !open;
  els.infoBtn.setAttribute('aria-pressed', String(open));
  prefs.set('info', open);
  if (open) updateInfo();
  // The stage just changed width.
  requestAnimationFrame(() => (fitMode ? fitToWindow() : layout()));
}

function row(label, value, title) {
  const dt = document.createElement('dt');
  dt.textContent = label;
  const dd = document.createElement('dd');
  dd.textContent = value;
  if (title) dd.title = title;
  return [dt, dd];
}

async function updateInfo() {
  if (!infoOpen()) return;
  const token = ++infoToken;
  const entry = list[index];
  if (!entry) { els.infoList.replaceChildren(); return; }
  let size = NaN;
  let modified = 0;
  if (entry.file) {
    size = entry.file.size;
    modified = entry.file.lastModified;
  } else if (entry.path && IS_TAURI) {
    try { ({ size, modified } = await invoke('image_info', { path: entry.path })); } catch {}
  }
  if (token !== infoToken) return;
  const loaded = img && list[index] === entry;
  const rows = [
    row('Name', entry.name, entry.name),
    row('Dimensions', loaded ? `${natW} × ${natH} px` : '—'),
    row('Megapixels', loaded ? megapixels(natW, natH) : '—'),
    row('File size', formatBytes(size)),
    row('Format', formatName(entry.name) + (extOf(entry.name) ? ` (.${extOf(entry.name)})` : '')),
    row('Modified', modified ? new Date(modified).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : '—'),
  ];
  if (list.length > 1) rows.push(row('Position', `${index + 1} of ${list.length} in folder`));
  if (entry.path) rows.push(row('Folder', dirName(entry.path), entry.path));
  els.infoList.replaceChildren(...rows.flat());
}

/* ---------- help ---------- */
let helpReturnFocus = null;
function helpOpen() { return !els.help.hidden; }
function toggleHelp(force) {
  const open = force ?? !helpOpen();
  if (open === helpOpen()) return;
  els.help.hidden = !open;
  if (open) {
    helpReturnFocus = document.activeElement;
    $('#help-close').focus();
  } else {
    (helpReturnFocus && helpReturnFocus.focus ? helpReturnFocus : els.stage).focus({ preventScroll: true });
  }
}

/* ---------- full screen ---------- */
async function isFullscreen() {
  if (IS_TAURI) { try { return await getCurrentWindow().isFullscreen(); } catch { return false; } }
  return !!document.fullscreenElement;
}

async function setFullscreen(on) {
  try {
    if (IS_TAURI) await getCurrentWindow().setFullscreen(on);
    else if (on) await root.requestFullscreen();
    else if (document.fullscreenElement) await document.exitFullscreen();
  } catch { toast('Full screen is not available here'); return; }
  root.toggleAttribute('data-full', on);
  requestAnimationFrame(() => (fitMode ? fitToWindow() : layout()));
}

async function toggleFullscreen() {
  await setFullscreen(!(await isFullscreen()));
}

document.addEventListener('fullscreenchange', () => {
  root.toggleAttribute('data-full', !!document.fullscreenElement);
});

/* ---------- pointer: pan, pinch, double-click ---------- */
const pointers = new Map();
let pan = null;
let pinch = null;

function stagePoint(e) {
  const r = els.stage.getBoundingClientRect();
  return { x: e.clientX - r.left, y: e.clientY - r.top };
}

els.stage.addEventListener('pointerdown', (e) => {
  if (!img || e.target.closest('.edge')) return;
  if (e.pointerType === 'mouse' && e.button !== 0 && e.button !== 1) return;
  els.stage.setPointerCapture(e.pointerId);
  pointers.set(e.pointerId, stagePoint(e));
  cancelAnimationFrame(tweenRaf);
  tweenTarget = 0;
  if (pointers.size === 2) {
    const [a, b] = [...pointers.values()];
    pinch = { dist: Math.hypot(a.x - b.x, a.y - b.y) || 1, scale };
    pan = null;
  } else if (pointers.size === 1) {
    const p = stagePoint(e);
    pan = { x: p.x, y: p.y, ox, oy };
    els.stage.classList.add('panning');
  }
});

els.stage.addEventListener('pointermove', (e) => {
  if (!pointers.has(e.pointerId)) return;
  pointers.set(e.pointerId, stagePoint(e));
  if (pinch && pointers.size >= 2) {
    const [a, b] = [...pointers.values()];
    const dist = Math.hypot(a.x - b.x, a.y - b.y) || 1;
    zoomAt(pinch.scale * (dist / pinch.dist), (a.x + b.x) / 2, (a.y + b.y) / 2);
  } else if (pan) {
    const p = stagePoint(e);
    ox = pan.ox + (p.x - pan.x);
    oy = pan.oy + (p.y - pan.y);
    layout();
  }
});

function endPointer(e) {
  pointers.delete(e.pointerId);
  if (pointers.size < 2) pinch = null;
  if (pointers.size === 0) { pan = null; els.stage.classList.remove('panning'); }
}
els.stage.addEventListener('pointerup', endPointer);
els.stage.addEventListener('pointercancel', endPointer);

els.stage.addEventListener('dblclick', (e) => {
  if (!img || e.target.closest('.edge')) return;
  const p = stagePoint(e);
  if (fitMode) {
    const fit = currentFitScale();
    zoomAnimated(Math.abs(fit - 1) < 0.01 ? 2 : 1, p.x, p.y);
  } else {
    animateFit();
  }
});

// Wheel zooms to the cursor. Ctrl+wheel is how WebView2 and Chromium report a
// trackpad pinch; it zooms the same way. A sideways trackpad swipe pans.
els.stage.addEventListener('wheel', (e) => {
  e.preventDefault();
  if (!img) return;
  cancelAnimationFrame(tweenRaf);
  tweenTarget = 0;
  if (!e.ctrlKey && Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
    ox -= e.deltaX;
    layout();
    return;
  }
  const p = stagePoint(e);
  zoomAt(scale * wheelFactor(e.deltaY, e.deltaMode, e.ctrlKey ? 2.5 : 1), p.x, p.y);
}, { passive: false });

// Safari / WKWebView trackpad pinch.
let gestureStart = 1;
els.stage.addEventListener('gesturestart', (e) => { e.preventDefault(); gestureStart = scale; });
els.stage.addEventListener('gesturechange', (e) => {
  e.preventDefault();
  const p = stagePoint(e);
  zoomAt(gestureStart * e.scale, p.x, p.y);
});

// Stop the browser's own page zoom wherever the pointer is.
window.addEventListener('wheel', (e) => { if (e.ctrlKey) e.preventDefault(); }, { passive: false });

new ResizeObserver(() => {
  if (img) (fitMode ? fitToWindow() : layout());
  if (darkPanelOpen()) toggleDarkPanel(true); // keep it under its button
  closeMenu();
}).observe(els.stage);

// Moving the window to a screen with other scaling changes what 100% means.
(function watchPixelRatio() {
  matchMedia(`(resolution: ${dpr()}dppx)`).addEventListener('change', () => {
    watchPixelRatio();
    if (img) (fitMode ? fitToWindow() : layout());
  }, { once: true });
})();

/* ---------- keyboard ---------- */
const NON_TEXT_INPUT = new Set(['button', 'checkbox', 'color', 'file', 'image', 'radio', 'reset', 'submit']);
function inTextEntry(target) {
  if (!target) return false;
  if (target.isContentEditable) return true;
  const tag = (target.tagName || '').toLowerCase();
  if (tag === 'textarea' || tag === 'select') return true;
  return tag === 'input' && !NON_TEXT_INPUT.has((target.type || '').toLowerCase());
}

window.addEventListener('keydown', (e) => {
  const mod = e.ctrlKey || e.metaKey;
  const key = e.key;

  // The rename box owns the keyboard while it is open.
  if (renameOpen()) {
    if (key === 'Escape') { e.preventDefault(); closeRename(); }
    return;
  }

  if (menuOpen()) {
    const items = menuItems();
    const at = items.indexOf(document.activeElement);
    if (key === 'Escape' || key === 'Tab') {
      e.preventDefault();
      closeMenu();
      els.stage.focus({ preventScroll: true });
      return;
    }
    if (key === 'ArrowDown' || key === 'ArrowUp') {
      e.preventDefault();
      const d = key === 'ArrowDown' ? 1 : -1;
      items[(at + d + items.length) % items.length]?.focus();
      return;
    }
    if (key === 'Home' || key === 'End') {
      e.preventDefault();
      (key === 'Home' ? items[0] : items[items.length - 1])?.focus();
      return;
    }
    if (key === 'Enter' || key === ' ') return; // the focused item's own click
    closeMenu(); // any other key closes the menu and does its usual job
  }

  if (key === 'Escape') {
    if (helpOpen()) { toggleHelp(false); e.preventDefault(); return; }
    if (darkPanelOpen()) { toggleDarkPanel(false); els.darkOptions.focus(); e.preventDefault(); return; }
    if (root.hasAttribute('data-full')) { setFullscreen(false); e.preventDefault(); return; }
    return;
  }

  if (helpOpen()) {
    if (key === '?' || key === 'Tab') { e.preventDefault(); if (key === '?') toggleHelp(false); }
    return;
  }

  // A focused text box keeps every plain key; a focused slider only the keys
  // that move it, so D, [ ] and the rest still work after dragging it.
  if (!mod && !/^F\d+$/.test(key)) {
    if (e.target?.type === 'range') {
      if (/^(Arrow\w+|Home|End|Page(Up|Down))$/.test(key)) return;
    } else if (inTextEntry(e.target)) return;
  }

  if (key === 'F11') { e.preventDefault(); toggleFullscreen(); return; }

  if (mod) {
    const k = key.toLowerCase();
    if (k === 'o') { e.preventDefault(); e.shiftKey ? openInNewWindow() : openViaPicker(); return; }
    if (k === 's') { e.preventDefault(); saveDarkCopy(); return; }
    if (k === 'c' && e.shiftKey) { e.preventDefault(); copyPath(); return; }
    if (k === 'z' && !e.shiftKey && CAN_UNDO_DELETE) { e.preventDefault(); undoDelete(); return; }
    if (k === 'c' && !String(window.getSelection?.() || '')) { e.preventDefault(); copyImage(); return; }
    if (k === 'w' && IS_TAURI) { e.preventDefault(); getCurrentWindow().close().catch(() => {}); return; }
    if (key === '=' || key === '+') { e.preventDefault(); zoomStep(1); return; }
    if (key === '-' || key === '_') { e.preventDefault(); zoomStep(-1); return; }
    if (key === '0') { e.preventDefault(); animateFit(); return; }
    if (key === '1') { e.preventDefault(); actualSize(); return; }
    return;
  }
  if (e.altKey) return;

  switch (key) {
    case 'ArrowRight': case 'PageDown': go(1); break;
    case 'ArrowLeft': case 'PageUp': go(-1); break;
    case 'Home': goTo(0); break;
    case 'End': goTo(list.length - 1); break;
    case '+': case '=': zoomStep(1); break;
    case '-': case '_': zoomStep(-1); break;
    case '0': animateFit(); break;
    case '1': actualSize(); break;
    // Shift, not the letter's case, so Caps Lock does not flip the meaning.
    case 'r': case 'R': rotate(e.shiftKey ? -1 : 1); break;
    case 'h': case 'H': flip(true); break;
    case 'v': case 'V': flip(false); break;
    case 'd': case 'D':
      if (e.shiftKey) setDarkMode(dark.mode === 'invert' ? 'dim' : 'invert', true);
      else toggleDark();
      break;
    case '[': nudgeStrength(-5); break;
    case ']': nudgeStrength(5); break;
    case 'i': case 'I': toggleInfo(); break;
    // Holding Del must not bin one image after another (Undo only brings back the last).
    case 'Delete': if (!e.repeat) deleteCurrent(); break;
    case 'F2': if (!e.repeat) openRename(); break;
    case 'ContextMenu': openMenuFromButton(true); break;
    case '?': toggleHelp(true); break;
    case 'f': case 'F': toggleFullscreen(); break;
    default: return;
  }
  e.preventDefault();
});

// Keep Tab inside the shortcuts dialog while it is open.
els.help.addEventListener('keydown', (e) => {
  if (e.key === 'Tab') { e.preventDefault(); $('#help-close').focus(); }
});

/* ---------- drag and drop ---------- */
let dragDepth = 0;
if (IS_TAURI) {
  // Rust grants the dropped files before announcing them, so only its
  // "dropped-files" event opens anything; Tauri's own events drive the overlay.
  // Scoped to this window: an unscoped listen() also hears drags over every
  // other open window, and lit the overlay in all of them.
  const thisWebview = { target: { kind: 'Webview', label: getCurrentWindow().label } };
  listen('tauri://drag-enter', () => els.drop.classList.add('on'), thisWebview);
  listen('tauri://drag-leave', () => els.drop.classList.remove('on'), thisWebview);
  listen('tauri://drag-drop', () => els.drop.classList.remove('on'), thisWebview);
  listen('dropped-files', (e) => {
    els.drop.classList.remove('on');
    const first = (e.payload || [])[0];
    if (first) openPath(first);
    else toast('That is not an image this app can open');
  }, { target: { kind: 'WebviewWindow', label: getCurrentWindow().label } });
} else {
  window.addEventListener('dragenter', (e) => { e.preventDefault(); dragDepth++; els.drop.classList.add('on'); });
  window.addEventListener('dragover', (e) => { e.preventDefault(); });
  window.addEventListener('dragleave', (e) => {
    e.preventDefault();
    if (--dragDepth <= 0) { dragDepth = 0; els.drop.classList.remove('on'); }
  });
  window.addEventListener('drop', (e) => {
    e.preventDefault();
    dragDepth = 0;
    els.drop.classList.remove('on');
    if (e.dataTransfer?.files?.length) openFiles(e.dataTransfer.files);
  });
}

// Paste an image (browser and desktop alike).
window.addEventListener('paste', (e) => {
  if (inTextEntry(e.target)) return;
  const file = [...(e.clipboardData?.files || [])].find((f) => /^image\//.test(f.type));
  if (!file) return;
  e.preventDefault();
  const named = new File([file], file.name && file.name !== 'image.png' ? file.name : 'Pasted image.png', { type: file.type });
  openFiles([named]);
});

/* ---------- buttons ---------- */
$('#btn-open').addEventListener('click', openViaPicker);
$('#empty-open').addEventListener('click', openViaPicker);
$('#btn-prev').addEventListener('click', () => go(-1));
$('#btn-next').addEventListener('click', () => go(1));
$('#edge-prev').addEventListener('click', () => go(-1));
$('#edge-next').addEventListener('click', () => go(1));
$('#btn-zoom-in').addEventListener('click', () => zoomStep(1));
$('#btn-zoom-out').addEventListener('click', () => zoomStep(-1));
els.zoomval.addEventListener('click', () => actualSize());
els.fit.addEventListener('click', animateFit);
$('#btn-rotate').addEventListener('click', (e) => rotate(e.shiftKey ? -1 : 1));
$('#btn-flip').addEventListener('click', (e) => flip(!e.shiftKey));
els.dark.addEventListener('click', toggleDark);
els.darkOptions.addEventListener('click', (e) => { e.stopPropagation(); toggleDarkPanel(); });
els.darkPanel.addEventListener('click', (e) => e.stopPropagation());
document.addEventListener('click', () => { if (darkPanelOpen()) toggleDarkPanel(false); });
els.darkMode.addEventListener('click', (e) => {
  const b = e.target.closest('button[data-val]');
  if (b) setDarkMode(b.dataset.val, false);
});
els.darkStrength.addEventListener('input', () => {
  dark.strength[dark.mode] = clampStrength(els.darkStrength.value);
  dark.on = true;
  applyDark();
});
$('#btn-save-dark').addEventListener('click', saveDarkCopy);

// File actions menu
$('#delete-label').textContent = `Move to ${TRASH}`;
$('#help-delete').textContent = `Move to ${TRASH}`;
if (IS_MAC) $('#show-label').textContent = 'Show in Finder';
els.more.addEventListener('click', (e) => {
  e.stopPropagation();
  if (menuOpen()) closeMenu();
  else openMenuFromButton(e.detail === 0); // detail 0: Enter/Space, not a mouse click
});
els.menu.addEventListener('click', (e) => {
  e.stopPropagation();
  const b = e.target.closest('button[data-act]');
  if (!b || b.disabled) return;
  closeMenu();
  MENU_ACTIONS[b.dataset.act]?.();
});
document.addEventListener('click', closeMenu);
window.addEventListener('blur', closeMenu);
els.stage.addEventListener('contextmenu', (e) => {
  if (!IS_TAURI || !img) return; // the browser keeps its own menu
  e.preventDefault();
  openMenu(e.clientX, e.clientY, false);
});

// Rename dialog
els.renameForm.addEventListener('submit', (e) => { e.preventDefault(); submitRename(); });
$('#rename-cancel').addEventListener('click', closeRename);
els.rename.addEventListener('click', (e) => { if (e.target === els.rename) closeRename(); });
els.renameInput.addEventListener('input', () => { els.renameError.textContent = ''; });
$('#btn-copy').addEventListener('click', copyImage);
els.infoBtn.addEventListener('click', () => toggleInfo());
$('#btn-help').addEventListener('click', () => toggleHelp(true));
$('#help-close').addEventListener('click', () => toggleHelp(false));
els.help.addEventListener('click', (e) => { if (e.target === els.help) toggleHelp(false); });
$('#btn-full').addEventListener('click', toggleFullscreen);
els.fileInput.addEventListener('change', () => {
  if (els.fileInput.files?.length) openFiles(els.fileInput.files);
  els.fileInput.value = '';
});

// Full screen hides the toolbar; bring it back while the pointer is near the top.
window.addEventListener('pointermove', (e) => {
  if (!root.hasAttribute('data-full')) return;
  root.toggleAttribute('data-bar-peek', e.clientY < 64);
});

/* ---------- boot ---------- */
applyDark();
if (prefs.get('info', false) === true) toggleInfo(true);
showEmpty();

let externalOpenListener = Promise.resolve();
if (IS_TAURI) {
  externalOpenListener = listen('open-file', async (e) => {
    if (!e.payload) return;
    try {
      if (await invoke('claim_external_open', { path: e.payload })) await openPath(e.payload);
    } catch { toast('Could not open that file'); }
  }, { target: { kind: 'WebviewWindow', label: getCurrentWindow().label } });
  externalOpenListener.catch(() => {});
}

const boot = (async function boot() {
  const params = new URLSearchParams(location.search);
  if (IS_TAURI) {
    const requested = params.get('file');
    if (requested) {
      try {
        const owned = params.get('externalOpen') !== '1' ||
          await invoke('claim_external_open', { path: requested });
        if (owned) await openPath(requested);
      } catch { toast('Could not open that file'); }
    } else {
      let initial = null;
      try { initial = await invoke('initial_file'); } catch {}
      if (initial) await openPath(initial).catch(() => toast('Could not open that file'));
    }
  } else {
    // Dev/preview convenience for the browser build: ?src=samples/x.png
    const src = params.get('src');
    if (src) {
      try {
        const blob = await (await fetch(src)).blob();
        openFiles([new File([blob], baseName(src), { type: blob.type })]);
      } catch { toast('Could not load ' + baseName(src)); }
    }
  }
  els.stage.focus({ preventScroll: true });
})();

boot.finally(async () => {
  if (!IS_TAURI) return;
  // Once per app start: only the first window checks.
  if (prefs.get('autoUpdate', false) === true && getCurrentWindow().label === 'main') {
    setTimeout(() => checkForUpdate(true), 3000);
  }
  await externalOpenListener;
  await invoke('external_open_ready');
}).catch(() => toast('Could not finish startup'));
