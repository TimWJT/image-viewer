/* Runs synchronously in <head>, before the stylesheet and application bundle,
   so a reload with image dark mode on never flashes the bright image first.
   The app UI itself follows the system light/dark setting through CSS alone. */
(() => {
  try {
    if (JSON.parse(sessionStorage.getItem('imgv.darkOn')) === true) {
      document.documentElement.setAttribute('data-dark-image', 'on');
    }
  } catch { /* storage blocked: start with dark mode off */ }
})();

/* Desktop app: start loading the image the window was opened with now, while
   the app script is still loading; main.js picks up this element
   (adoptEarlyImage). TIFF and HEIC take their own quick-preview route, and a
   file passed from outside must be claimed first, so those wait. */
(() => {
  try {
    const tauri = window.__TAURI_INTERNALS__;
    const params = new URLSearchParams(location.search);
    const file = params.get('file');
    if (!tauri || !file || params.get('externalOpen') === '1' || /\.(tiff?|hei[cf])$/i.test(file)) return;
    const img = new Image();
    img.decoding = 'async';
    img.crossOrigin = 'anonymous'; // as main.js: keeps canvas export untainted
    img.src = tauri.convertFileSrc(file, 'asset');
    window.__imgvEarly = img;
  } catch { /* main.js loads it the usual way */ }
})();
