//! The small copy a camera or phone stores inside its own JPEG: the "large
//! thumbnail" of an MPF file (cameras: often 1620 × 1080) or, rarely big
//! enough, the EXIF thumbnail. Pulling it out takes a few ms, while the page needs
//! 100–350 ms to decode the full photo, so it shows first and the full photo
//! replaces it (ai-notes/perf-2026-12-11.md).
//!
//! Only plain byte parsing: no decoding, and nothing here trusts a length or
//! offset without a bounds check.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Headers (EXIF, MPF, SOF) are read from this much of the file's start.
const HEAD: usize = 256 * 1024;
/// Below this many pixels the page decodes the photo fast enough on its own.
const MIN_FULL_PIXELS: u64 = 2_000_000;
/// A smaller copy only flashes up blurred, and the full photo then arrives
/// later than it would have (measured): not worth showing.
const MIN_PREVIEW_LONG_SIDE: u32 = 1000;
/// An embedded copy bigger than this is not a preview.
const MAX_PREVIEW_BYTES: u32 = 4 * 1024 * 1024;
/// MPF image types that are smaller copies of the main image.
const MPF_LARGE_THUMBNAILS: [u32; 2] = [0x01_0001, 0x01_0002];

pub struct Preview {
    /// The full photo's size as the page shows it (EXIF orientation applied).
    pub width: u32,
    pub height: u32,
    /// A JPEG the page can show as is (same orientation as the full photo).
    pub bytes: Vec<u8>,
}

/// The best embedded preview of the JPEG at `path`, or None.
pub fn jpeg_preview(path: &Path) -> Option<Preview> {
    let mut file = File::open(path).ok()?;
    let mut head = Vec::with_capacity(HEAD);
    file.by_ref().take(HEAD as u64).read_to_end(&mut head).ok()?;
    let info = scan(&head)?;
    let (w, h) = info.size?;
    if u64::from(w) * u64::from(h) < MIN_FULL_PIXELS {
        return None;
    }

    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for (off, len) in info.mpf {
        if !(4..=MAX_PREVIEW_BYTES).contains(&len) {
            continue;
        }
        let mut buf = vec![0u8; len as usize];
        if file.seek(SeekFrom::Start(off)).is_ok() && file.read_exact(&mut buf).is_ok() {
            candidates.push(buf);
        }
    }
    if let Some((off, len)) = info.thumb {
        if let Some(b) = head.get(off..off + len) {
            candidates.push(b.to_vec());
        }
    }

    let (_, _, best) = candidates
        .into_iter()
        .filter_map(|b| {
            let (pw, ph) = scan(&b)?.size?;
            Some((pw, ph, b))
        })
        // Same shape as the photo (2%): a letterboxed thumbnail would jump.
        .filter(|&(pw, ph, _)| {
            pw < w && ph < h && pw.max(ph) >= MIN_PREVIEW_LONG_SIDE && {
                let a = u64::from(pw) * u64::from(h);
                let b = u64::from(ph) * u64::from(w);
                a.abs_diff(b) * 50 <= a.max(b)
            }
        })
        .max_by_key(|&(pw, ph, _)| u64::from(pw) * u64::from(ph))?;

    let bytes = with_orientation(&best, info.orientation)?;
    let (width, height) = if (5..=8).contains(&info.orientation) { (h, w) } else { (w, h) };
    Some(Preview { width, height, bytes })
}

struct Scan {
    /// Stored width and height from the SOF marker.
    size: Option<(u32, u32)>,
    orientation: u16,
    /// EXIF thumbnail: offset and length within the scanned bytes.
    thumb: Option<(usize, usize)>,
    /// MPF large thumbnails: absolute file offset and length.
    mpf: Vec<(u64, u32)>,
}

fn be16(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(d.get(i..i + 2)?.try_into().ok()?))
}

/// TIFF-style reads (EXIF and MPF) in the block's own byte order.
struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn new(d: &[u8]) -> Option<Tiff<'_>> {
        let le = match d.get(0..4)? {
            b"II*\0" => true,
            b"MM\0*" => false,
            _ => return None,
        };
        Some(Tiff { d, le })
    }
    fn u16(&self, i: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(i..i + 2)?.try_into().ok()?;
        Some(if self.le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) })
    }
    fn u32(&self, i: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(i..i + 4)?.try_into().ok()?;
        Some(if self.le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) })
    }
    /// (tag, type, count, value-or-offset field position) of each entry of the IFD at `at`.
    fn entries(&self, at: usize) -> Option<Vec<(u16, u16, u32, usize)>> {
        let n = self.u16(at)? as usize;
        if n > 512 {
            return None;
        }
        let mut out = Vec::with_capacity(n);
        for k in 0..n {
            let e = at + 2 + 12 * k;
            out.push((self.u16(e)?, self.u16(e + 2)?, self.u32(e + 4)?, e + 8));
        }
        Some(out)
    }
    fn next_ifd(&self, at: usize) -> Option<usize> {
        let n = self.u16(at)? as usize;
        Some(self.u32(at + 2 + 12 * n)? as usize)
    }
}

/// Walks the JPEG's header segments up to the image data.
fn scan(d: &[u8]) -> Option<Scan> {
    if d.get(0..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut s = Scan { size: None, orientation: 1, thumb: None, mpf: Vec::new() };
    let mut i = 2;
    let mut seen_exif = false;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            return None;
        }
        let m = d[i + 1];
        if m == 0xFF {
            i += 1; // fill byte
            continue;
        }
        if m == 0x01 || (0xD0..=0xD8).contains(&m) {
            i += 2;
            continue;
        }
        if m == 0xD9 || m == 0xDA {
            break;
        }
        let len = be16(d, i + 2)? as usize;
        if len < 2 {
            return None;
        }
        let body = i + 4;
        let end = i + 2 + len;
        match m {
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => {
                let h = be16(d, body + 1)?;
                let w = be16(d, body + 3)?;
                s.size = Some((u32::from(w), u32::from(h)));
            }
            0xE1 if !seen_exif && d.get(body..body + 6) == Some(b"Exif\0\0") => {
                seen_exif = true;
                let t0 = body + 6;
                if let Some(seg) = d.get(t0..end.min(d.len())) {
                    exif(seg, t0, &mut s);
                }
            }
            0xE2 if d.get(body..body + 4) == Some(b"MPF\0") => {
                let t0 = body + 4;
                if let Some(seg) = d.get(t0..end.min(d.len())) {
                    mpf(seg, t0 as u64, &mut s);
                }
            }
            _ => {}
        }
        i = end;
    }
    Some(s)
}

/// Orientation (IFD0) and the thumbnail (IFD1) of an EXIF block that starts
/// at `t0` in the scanned bytes.
fn exif(seg: &[u8], t0: usize, s: &mut Scan) {
    let Some(t) = Tiff::new(seg) else { return };
    let Some(ifd0) = t.u32(4).map(|v| v as usize) else { return };
    if let Some(es) = t.entries(ifd0) {
        for (tag, typ, _, at) in es {
            if tag == 0x0112 && typ == 3 {
                s.orientation = t.u16(at).filter(|o| (1..=8).contains(o)).unwrap_or(1);
            }
        }
    }
    let Some(ifd1) = t.next_ifd(ifd0).filter(|&o| o != 0) else { return };
    let Some(es) = t.entries(ifd1) else { return };
    let (mut off, mut len) = (None, None);
    for (tag, _, _, at) in es {
        match tag {
            0x0201 => off = t.u32(at),
            0x0202 => len = t.u32(at),
            _ => {}
        }
    }
    if let (Some(off), Some(len)) = (off, len) {
        let (off, len) = (off as usize, len as usize);
        if len > 0 && off.checked_add(len).is_some_and(|e| e <= seg.len()) {
            s.thumb = Some((t0 + off, len));
        }
    }
}

/// Large thumbnails listed in an MPF block whose TIFF header is at file
/// offset `t0` (MPF offsets count from there).
fn mpf(seg: &[u8], t0: u64, s: &mut Scan) {
    let Some(t) = Tiff::new(seg) else { return };
    let Some(ifd) = t.u32(4).map(|v| v as usize) else { return };
    let Some(es) = t.entries(ifd) else { return };
    for (tag, _, count, at) in es {
        if tag != 0xB002 {
            continue;
        }
        let Some(list) = t.u32(at).map(|v| v as usize) else { return };
        for k in 0..(count as usize / 16).min(16) {
            let e = list + 16 * k;
            let (Some(attr), Some(size), Some(off)) = (t.u32(e), t.u32(e + 4), t.u32(e + 8)) else {
                return;
            };
            // Offset 0 is the main image itself.
            if off != 0 && MPF_LARGE_THUMBNAILS.contains(&(attr & 0x00FF_FFFF)) {
                s.mpf.push((t0 + u64::from(off), size));
            }
        }
    }
}

/// `jpeg` with its own EXIF removed and, unless `orientation` is 1, a minimal
/// EXIF block saying `orientation` instead, so the page turns it the same way
/// as the full photo.
fn with_orientation(jpeg: &[u8], orientation: u16) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(jpeg.len() + 40);
    out.extend_from_slice(&[0xFF, 0xD8]);
    if orientation != 1 {
        out.extend_from_slice(&[0xFF, 0xE1, 0x00, 34]);
        out.extend_from_slice(b"Exif\0\0MM\0*\0\0\0\x08");
        out.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        out.extend_from_slice(&orientation.to_be_bytes());
        out.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    }
    let mut i = 2;
    loop {
        if *jpeg.get(i)? != 0xFF {
            return None;
        }
        let m = *jpeg.get(i + 1)?;
        if m == 0xDA {
            out.extend_from_slice(&jpeg[i..]);
            return Some(out);
        }
        if m == 0xFF || m == 0x01 || (0xD0..=0xD8).contains(&m) {
            let step = if m == 0xFF { 1 } else { 2 };
            if m != 0xFF && m != 0xD8 {
                out.extend_from_slice(&jpeg[i..i + 2]);
            }
            i += step;
            continue;
        }
        let end = i + 2 + be16(jpeg, i + 2)? as usize;
        let seg = jpeg.get(i..end)?;
        let is_exif = m == 0xE1 && seg.get(4..10) == Some(b"Exif\0\0");
        if !is_exif {
            out.extend_from_slice(seg);
        }
        i = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny JPEG header: SOI, optional extra segments, SOF0 w×h, SOS.
    fn jpeg(w: u16, h: u16, extra: &[u8]) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8];
        v.extend_from_slice(extra);
        v.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8]);
        v.extend_from_slice(&h.to_be_bytes());
        v.extend_from_slice(&w.to_be_bytes());
        v.extend_from_slice(&[1, 1, 0x11, 0]);
        v.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 0x12, 0x34, 0xFF, 0xD9]);
        v
    }

    /// An EXIF APP1 (big-endian) with an orientation and a thumbnail.
    fn exif_app1(orientation: u16, thumb: &[u8]) -> Vec<u8> {
        let mut t = b"MM\0*\0\0\0\x08".to_vec();
        // IFD0: 1 entry, next IFD at 8+2+12+4 = 26.
        t.extend_from_slice(&[0, 1, 0x01, 0x12, 0, 3, 0, 0, 0, 1]);
        t.extend_from_slice(&orientation.to_be_bytes());
        t.extend_from_slice(&[0, 0, 0, 0, 0, 26]);
        // IFD1 at 26: 2 entries, then thumbnail at 26+2+24+4 = 56.
        t.extend_from_slice(&[0, 2]);
        t.extend_from_slice(&[0x02, 0x01, 0, 4, 0, 0, 0, 1, 0, 0, 0, 56]);
        t.extend_from_slice(&[0x02, 0x02, 0, 4, 0, 0, 0, 1]);
        t.extend_from_slice(&(thumb.len() as u32).to_be_bytes());
        t.extend_from_slice(&[0, 0, 0, 0]);
        t.extend_from_slice(thumb);
        let mut seg = vec![0xFF, 0xE1];
        seg.extend_from_slice(&((t.len() + 8) as u16).to_be_bytes());
        seg.extend_from_slice(b"Exif\0\0");
        seg.extend_from_slice(&t);
        seg
    }

    fn write(name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("imgv-embedded-{}-{name}", std::process::id()));
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn finds_exif_thumbnail_and_keeps_orientation() {
        let thumb = jpeg(1200, 900, &exif_app1(3, &[]));
        let p = write("a.jpg", &jpeg(4000, 3000, &exif_app1(6, &thumb)));
        let pv = jpeg_preview(&p).expect("preview");
        std::fs::remove_file(&p).ok();
        assert_eq!((pv.width, pv.height), (3000, 4000), "turned size");
        let s = scan(&pv.bytes).unwrap();
        assert_eq!(s.size, Some((1200, 900)));
        assert_eq!(s.orientation, 6, "the photo's orientation, not the thumbnail's own");
    }

    #[test]
    fn upright_preview_has_no_exif() {
        let thumb = jpeg(1200, 900, &exif_app1(8, &[]));
        let p = write("b.jpg", &jpeg(4000, 3000, &exif_app1(1, &thumb)));
        let pv = jpeg_preview(&p).expect("preview");
        std::fs::remove_file(&p).ok();
        assert_eq!(scan(&pv.bytes).unwrap().orientation, 1);
        assert!(!pv.bytes.windows(6).any(|w| w == b"Exif\0\0"));
    }

    #[test]
    fn skips_wrong_shape_and_small_photos() {
        let thumb = jpeg(1200, 900, &[]);
        let p = write("c.jpg", &jpeg(6000, 4000, &exif_app1(1, &thumb)));
        assert!(jpeg_preview(&p).is_none(), "4:3 thumbnail of a 3:2 photo");
        let tiny = jpeg(160, 120, &[]);
        let p3 = write("f.jpg", &jpeg(4000, 3000, &exif_app1(1, &tiny)));
        assert!(jpeg_preview(&p3).is_none(), "too small to be worth a flash");
        std::fs::remove_file(&p3).ok();
        let p2 = write("d.jpg", &jpeg(1600, 1200, &exif_app1(1, &thumb)));
        assert!(jpeg_preview(&p2).is_none(), "small photo");
        std::fs::remove_file(&p).ok();
        std::fs::remove_file(&p2).ok();
    }

    #[test]
    fn garbage_is_none() {
        let p = write("e.jpg", b"\xFF\xD8\xFF\xE1\xFF\xFFExif\0\0MM\0*\xFF\xFF\xFF\xFF");
        assert!(jpeg_preview(&p).is_none());
        std::fs::remove_file(&p).ok();
    }

    /// Manual check on real photos: IMGV_EMBED_DIR=<folder> cargo test --release embedded_real -- --ignored --nocapture
    #[test]
    #[ignore]
    fn embedded_real() {
        let dir = std::env::var("IMGV_EMBED_DIR").expect("IMGV_EMBED_DIR");
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("jpg") || x.eq_ignore_ascii_case("jpeg")) {
                continue;
            }
            let t = std::time::Instant::now();
            let pv = jpeg_preview(&p);
            let us = t.elapsed().as_micros();
            match pv {
                Some(pv) => println!(
                    "{}: {:?} -> {}x{} full, {} KB ({us} us)",
                    p.file_name().unwrap().to_string_lossy(),
                    scan(&pv.bytes).and_then(|s| s.size),
                    pv.width,
                    pv.height,
                    pv.bytes.len() / 1024
                ),
                None => println!("{}: none ({us} us)", p.file_name().unwrap().to_string_lossy()),
            }
        }
    }
}
