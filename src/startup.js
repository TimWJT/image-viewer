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

/* A preview from preview_image (main.rs) as a <canvas>: 8 bytes of the full
   image's size, then a JPEG or PNG. createImageBitmap decodes on its own
   thread, so it never waits behind the full image's decode (an <img> would). */
window.__imgvPreview = async (buf) => {
  try {
    const bytes = new Uint8Array(buf);
    if (bytes.length <= 8) return null; // small image: no preview needed
    const size = new DataView(bytes.buffer, bytes.byteOffset, 8);
    const type = bytes[8] === 0x89 ? 'image/png' : 'image/jpeg';
    const bmp = await createImageBitmap(new Blob([bytes.subarray(8)], { type }));
    const el = document.createElement('canvas');
    el.width = bmp.width;
    el.height = bmp.height;
    el.getContext('bitmaprenderer').transferFromImageBitmap(bmp);
    return { img: el, w: size.getUint32(0, true), h: size.getUint32(4, true) };
  } catch {
    return null;
  }
};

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
    // A JPEG's own small copy (preview_image in main.rs), asked for alongside.
    if (/\.jpe?g$/i.test(file)) {
      window.__imgvEarlyPreview = {
        path: file,
        p: tauri.invoke('preview_image', { path: file, maxW: 4096, maxH: 4096 }).then(window.__imgvPreview, () => null),
      };
    }
  } catch { /* main.js loads it the usual way */ }
})();
