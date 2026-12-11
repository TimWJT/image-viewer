// Image Viewer — native shell.
//
// The entire UI is the same HTML page the browser build produces. Rust only
// does what a web page cannot: show the open dialog, read the image the user
// picked (and the other images in its folder), receive the file Windows/macOS
// hands us when someone double-clicks an image, and write a "-dark.png" copy.
//
// File access is grant-based. A path becomes readable only when the user
// hands it over: the open dialog (run here, not in the page), a drag-drop
// (seen here before the page hears about it), or the command line / "Open
// with". Granting a file also grants the other images in the same folder, so
// next/previous works. Nothing else on disk is reachable from the page.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::collections::{HashSet, VecDeque};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::UNIX_EPOCH;

use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

const IMAGE_EXTS: [&str; 12] = [
    "png", "jpg", "jpeg", "webp", "gif", "bmp", "avif", "svg", "tif", "tiff", "heic", "heif",
];

/// Formats the webview cannot show on Windows; Rust decodes them (see `wic`).
#[cfg(windows)]
const DECODED_EXTS: [&str; 4] = ["tif", "tiff", "heic", "heif"];

mod embedded;

fn ext_lower(p: &Path) -> Option<String> {
    p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
}

/// The file this process was launched with, if any. Taken exactly once by the
/// frontend during boot.
struct InitialFile(Mutex<Option<String>>);

/* ---------- grants ---------- */

#[derive(Default)]
struct GrantSet {
    /// Folders whose images may be read (the opened image's folder).
    dirs: HashSet<String>,
}

struct Grants(Mutex<GrantSet>);

/// The absolute path `raw` names, with `.` and `..` resolved without touching
/// the disk, or None if it is relative.
fn lexical_path(raw: &str) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for c in Path::new(raw).components() {
        match c {
            Component::Prefix(_) | Component::RootDir => out.push(c),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(s) => out.push(s),
        }
    }
    out.is_absolute().then_some(out)
}

/// Comparison key: Windows paths are case-insensitive.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy().into_owned();
    if cfg!(windows) {
        s.replace('/', "\\").to_lowercase()
    } else {
        s
    }
}

fn is_image_path(p: &Path) -> bool {
    // On Windows "notes.txt:x.png" names a hidden stream inside notes.txt, not
    // an image; no real file name contains ':' there.
    if cfg!(windows)
        && p
            .file_name()
            .map_or(true, |n| n.to_string_lossy().contains(':'))
    {
        return false;
    }
    p.extension()
        .and_then(|e| e.to_str())
        .map(|e| IMAGE_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

impl GrantSet {
    /// Grant an image the user handed over, and with it its folder. Returns
    /// the normalised path, or None for something that is not an image path.
    fn grant(&mut self, raw: &str) -> Option<PathBuf> {
        let path = lexical_path(raw)?;
        if !is_image_path(&path) {
            return None;
        }
        let dir = path.parent()?;
        self.dirs.insert(path_key(dir));
        Some(path)
    }

    fn dir_allowed(&self, dir: &Path) -> bool {
        self.dirs.contains(&path_key(dir))
    }

    /// An image in a granted folder. Purely lexical: nothing that fails here
    /// ever reaches the filesystem.
    fn readable(&self, raw: &str) -> Option<PathBuf> {
        let path = lexical_path(raw)?;
        if !is_image_path(&path) {
            return None;
        }
        self.dir_allowed(path.parent()?).then_some(path)
    }
}

fn grant(app: &tauri::AppHandle, raw: &str) -> Option<PathBuf> {
    app.state::<Grants>().0.lock().ok()?.grant(raw)
}

fn readable(grants: &Grants, raw: &str) -> Result<PathBuf, String> {
    grants
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .readable(raw)
        .ok_or_else(|| "that file was not opened in Image Viewer".to_string())
}

/// "shot.png" -> "shot-dark.png", then "shot-dark-2.png", …
fn dark_copy_name(source: &Path, n: u32) -> Option<String> {
    let stem = source.file_stem()?.to_string_lossy();
    Some(if n > 1 {
        format!("{stem}-dark-{n}.png")
    } else {
        format!("{stem}-dark.png")
    })
}

#[cfg(test)]
mod grant_tests {
    use super::*;

    fn root() -> &'static str {
        if cfg!(windows) {
            r"C:\Users\Tim\Pictures"
        } else {
            "/home/tim/Pictures"
        }
    }

    fn join(name: &str) -> String {
        format!("{}{}{}", root(), std::path::MAIN_SEPARATOR, name)
    }

    #[test]
    fn nothing_is_readable_before_a_grant() {
        let g = GrantSet::default();
        assert!(g.readable(&join("a.png")).is_none());
    }

    #[test]
    fn granting_an_image_opens_its_folder_images_only() {
        let mut g = GrantSet::default();
        assert!(g.grant(&join("a.png")).is_some());
        assert!(g.readable(&join("b.JPG")).is_some());
        assert!(g.readable(&join("notes.txt")).is_none());
        assert!(g.readable(&join(&format!("sub{}c.png", std::path::MAIN_SEPARATOR))).is_none());
        // `..` is resolved lexically, so it cannot climb out of the folder.
        assert!(g.readable(&join(&format!("..{}x.png", std::path::MAIN_SEPARATOR))).is_none());
        assert!(g.readable("relative.png").is_none());
    }

    #[test]
    fn non_images_are_never_granted() {
        let mut g = GrantSet::default();
        assert!(g.grant(&join("evil.exe")).is_none());
        assert!(g.readable(&join("a.png")).is_none());
    }

    #[test]
    fn windows_paths_compare_case_insensitively() {
        if !cfg!(windows) {
            return;
        }
        let mut g = GrantSet::default();
        g.grant(r"C:\Users\Tim\Pictures\a.png");
        assert!(g.readable(r"c:\users\tim\pictures\B.PNG").is_some());
        assert!(g.readable(r"c:/users/tim/pictures/b.png").is_some());
    }

    #[test]
    fn windows_hidden_streams_are_not_images() {
        if !cfg!(windows) {
            return;
        }
        let mut g = GrantSet::default();
        g.grant(r"C:\Users\Tim\Pictures\a.png");
        assert!(g.readable(r"C:\Users\Tim\Pictures\notes.txt:x.png").is_none());
        assert!(g.grant(r"C:\Users\Tim\Pictures\notes.txt:x.png").is_none());
    }

    /// Manual check against a real file, which is not committed:
    /// IMGV_DECODE_IN=photo.heic IMGV_DECODE_OUT=out.png cargo test -- --ignored
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn decode_a_real_file_with_windows_codecs() {
        let input = std::env::var("IMGV_DECODE_IN").expect("IMGV_DECODE_IN");
        let png = wic::decode_to_png(Path::new(&input)).expect("decodes");
        assert!(png.starts_with(&PNG_SIGNATURE));
        if let Ok(out) = std::env::var("IMGV_DECODE_OUT") {
            std::fs::write(out, png).unwrap();
        }
    }

    /// Manual check of previews: every image in IMGV_PREVIEW_DIR gets a
    /// "<name>.preview" next to it (8-byte size header removed), and timings.
    /// IMGV_PREVIEW_DIR=<scratch folder> cargo test --release previews -- --ignored --nocapture
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn previews_of_real_files() {
        let dir = PathBuf::from(std::env::var("IMGV_PREVIEW_DIR").expect("IMGV_PREVIEW_DIR"));
        for entry in std::fs::read_dir(&dir).unwrap() {
            let p = entry.unwrap().path();
            if !ext_lower(&p).is_some_and(|x| DECODED_EXTS.contains(&x.as_str())) {
                continue;
            }
            let t = std::time::Instant::now();
            let preview = wic::preview(&p, 1600, 900).expect("decodes");
            let ms = t.elapsed().as_millis();
            match preview {
                Some(pv) => {
                    println!("{}: {}x{} -> {} KB in {ms} ms", p.display(), pv.width, pv.height, pv.bytes.len() / 1024);
                    std::fs::write(p.with_extension("preview"), pv.bytes).unwrap();
                }
                None => println!("{}: no preview ({ms} ms)", p.display()),
            }
        }
    }

    /// Manual check on throwaway files (uses the real Recycle Bin):
    /// IMGV_FILE_TEST_DIR=<empty scratch folder> cargo test file_actions -- --ignored
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn file_actions_on_real_files() {
        let dir = PathBuf::from(std::env::var("IMGV_FILE_TEST_DIR").expect("IMGV_FILE_TEST_DIR"));
        let a = dir.join("imgv-test-a.png");
        let b = dir.join("imgv-test-b.png");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();

        // rename: refuses to replace, then renames, then a case-only change
        assert!(rename_file(&a, "imgv-test-b.png").unwrap_err().contains("already a file"));
        assert_eq!(std::fs::read(&b).unwrap(), b"b");
        let c = rename_file(&a, "imgv-test-c.png").unwrap();
        assert!(!a.exists() && std::fs::read(&c).unwrap() == b"a");
        let upper = rename_file(&c, "IMGV-TEST-C.png").unwrap();
        assert!(std::fs::read_dir(&dir).unwrap().any(|e| e.unwrap().file_name() == "IMGV-TEST-C.png"));

        // delete to the Recycle Bin, then undo
        trash::delete(&upper).unwrap();
        assert!(!upper.exists());
        restore_file(&upper).unwrap();
        assert_eq!(std::fs::read(&upper).unwrap(), b"a");

        // tidy up: the bin, not a hard delete
        trash::delete_all([&upper, &b]).unwrap();
    }

    #[test]
    fn rename_keeps_the_folder_and_the_file_type() {
        let src = Path::new("shot.PNG");
        assert!(rename_problem(src, "holiday.png").is_none());
        assert!(rename_problem(src, "a.b.png").is_none());
        assert!(rename_problem(src, "").is_some());
        assert!(rename_problem(src, "   ").is_some());
        assert!(rename_problem(src, "x.jpg").is_some());
        assert!(rename_problem(src, "noext").is_some());
        assert!(rename_problem(src, r"..\up.png").is_some());
        assert!(rename_problem(src, "sub/x.png").is_some());
        assert!(rename_problem(src, "a:b.png").is_some());
        assert!(rename_problem(src, "trailing.png.").is_some());
        assert!(rename_problem(src, " lead.png").is_some());
        assert!(rename_problem(src, "NUL.png").is_some());
        assert!(rename_problem(src, "com1.png").is_some());
        assert!(rename_problem(src, "Aux.old.png").is_some());
        assert!(rename_problem(src, "console.png").is_none());
        assert!(rename_problem(src, "com10.png").is_none());
    }

    #[test]
    fn dark_copy_names_never_reuse_the_original() {
        let p = Path::new("shot.final.png");
        assert_eq!(dark_copy_name(p, 1).unwrap(), "shot.final-dark.png");
        assert_eq!(dark_copy_name(p, 3).unwrap(), "shot.final-dark-3.png");
        assert_eq!(dark_copy_name(Path::new("photo.jpg"), 1).unwrap(), "photo-dark.png");
    }
}

/* ---------- external opens (second launch, macOS Apple Events) ---------- */

// One worker owns routing and the unclaimed queue. Window creation must not run
// in a synchronous IPC command or window-event callback (WebView2 deadlocks).
struct ExternalOpens(mpsc::Sender<OpenMessage>);

enum OpenMessage {
    Open(Option<String>),
    Ready(String),
    Destroyed(String),
    Claim {
        label: String,
        path: String,
        reply: mpsc::Sender<bool>,
    },
}

struct PendingOpen {
    path: String,
    recipient: Option<String>,
    notified: bool,
}

fn select_recipient<'a>(
    labels: impl IntoIterator<Item = &'a str>,
    unavailable: &HashSet<String>,
) -> Option<&'a str> {
    labels
        .into_iter()
        .filter(|label| {
            !unavailable.contains(*label) && (*label == "main" || label.starts_with("doc-"))
        })
        .min_by_key(|label| (*label != "main", *label))
}

fn external_recipient(
    app: &tauri::AppHandle,
    unavailable: &HashSet<String>,
) -> Option<tauri::WebviewWindow> {
    let mut windows = app.webview_windows();
    let label = select_recipient(windows.keys().map(String::as_str), unavailable)?.to_owned();
    windows.remove(&label)
}

fn revoke_recipient(pending: &mut VecDeque<PendingOpen>, label: &str) {
    for request in pending {
        if request.recipient.as_deref() == Some(label) {
            request.recipient = None;
            request.notified = false;
        }
    }
}

fn claim_pending(pending: &mut VecDeque<PendingOpen>, label: &str, path: &str, live: bool) -> bool {
    let index = pending.iter().position(|request| {
        live && request.recipient.as_deref() == Some(label)
            && request.path == path
            && request.notified
    });
    if let Some(index) = index {
        pending.remove(index);
        true
    } else {
        false
    }
}

fn focus_recipient(window: &tauri::WebviewWindow) {
    if let Err(error) = window.unminimize() {
        eprintln!("could not unminimise external-open recipient: {error}");
    }
    if let Err(error) = window.set_focus() {
        eprintln!("could not focus external-open recipient: {error}");
    }
}

fn route_external_opens(app: tauri::AppHandle, receiver: mpsc::Receiver<OpenMessage>) {
    let mut ready = HashSet::new();
    // Failed labels stay excluded as well as destroyed ones, so a delayed URL
    // or event can never claim a later assignment under a reused label.
    let mut unavailable = HashSet::new();
    let mut pending: VecDeque<PendingOpen> = VecDeque::new();
    let mut next_window = 0_u64;

    while let Ok(message) = receiver.recv() {
        match message {
            OpenMessage::Open(path) => {
                if let Some(path) = path {
                    pending.push_back(PendingOpen {
                        path,
                        recipient: None,
                        notified: false,
                    });
                } else if let Some(window) = external_recipient(&app, &unavailable) {
                    focus_recipient(&window);
                }
            }
            OpenMessage::Ready(label) => {
                if unavailable.contains(&label) {
                    continue;
                }
                ready.insert(label);
            }
            OpenMessage::Destroyed(label) => {
                if unavailable.contains(&label) {
                    continue;
                }
                ready.remove(&label);
                unavailable.insert(label.clone());
                revoke_recipient(&mut pending, &label);
            }
            OpenMessage::Claim { label, path, reply } => {
                if unavailable.contains(&label) {
                    let _ = reply.send(false);
                    continue;
                }
                // The frontend must claim BEFORE opening. An old event from a
                // destroyed recipient cannot claim a reassigned request.
                let live = app.get_webview_window(&label).is_some();
                let claimed = claim_pending(&mut pending, &label, &path, live);
                if reply.send(claimed).is_err() && claimed {
                    eprintln!("external-open recipient disconnected after accepting a request");
                }
            }
        }

        // Recover missing recipients even if their Destroyed message was lost.
        let missing: HashSet<_> = pending
            .iter()
            .filter_map(|request| request.recipient.as_ref())
            .filter(|label| app.get_webview_window(label).is_none())
            .cloned()
            .collect();
        for label in missing {
            revoke_recipient(&mut pending, &label);
            ready.remove(&label);
            unavailable.insert(label);
        }

        // One initial attempt and at most one immediate retry per message.
        for _attempt in 0..2 {
            let mut failed = None;
            let mut failed_creation = false;
            if pending.iter().any(|request| request.recipient.is_none()) {
                let window = match external_recipient(&app, &unavailable) {
                    Some(window) => Some(window),
                    None => {
                        let label = loop {
                            next_window += 1;
                            let label = format!("doc-external-{next_window}");
                            if !unavailable.contains(&label)
                                && app.get_webview_window(&label).is_none()
                            {
                                break label;
                            }
                        };
                        let request = pending
                            .iter_mut()
                            .find(|request| request.recipient.is_none())
                            .expect("an unassigned request exists");
                        let mut url = tauri::Url::parse("https://localhost/index.html")
                            .expect("static base URL is valid");
                        url.query_pairs_mut()
                            .append_pair("file", &request.path)
                            .append_pair("externalOpen", "1");
                        let relative = format!("index.html?{}", url.query().unwrap_or_default());
                        request.recipient = Some(label.clone());
                        request.notified = true; // URL notification, not acceptance.
                        match tauri::WebviewWindowBuilder::new(
                            &app,
                            &label,
                            tauri::WebviewUrl::App(relative.into()),
                        )
                        .title("Image Viewer")
                        .inner_size(1200.0, 820.0)
                        .zoom_hotkeys_enabled(PAGE_RECEIVES_PINCH)
                        .build()
                        {
                            Ok(window) => Some(window),
                            Err(error) => {
                                eprintln!("could not create external-open recipient {label}: {error}");
                                failed_creation = true;
                                failed = Some(label);
                                None
                            }
                        }
                    }
                };
                if let Some(window) = window {
                    focus_recipient(&window);
                    for request in &mut pending {
                        if request.recipient.is_none() {
                            request.recipient = Some(window.label().to_owned());
                        }
                    }
                }
            }

            if failed.is_none() {
                for request in &mut pending {
                    let Some(label) = request.recipient.as_deref() else {
                        continue;
                    };
                    if request.notified || !ready.contains(label) {
                        continue;
                    }
                    match app.emit_to(
                        tauri::EventTarget::webview_window(label),
                        "open-file",
                        request.path.clone(),
                    ) {
                        Ok(()) => request.notified = true,
                        Err(error) => {
                            eprintln!("external-open notification to {label} failed: {error}");
                            failed = Some(label.to_owned());
                            break;
                        }
                    }
                }
            }

            let Some(label) = failed else {
                break;
            };
            revoke_recipient(&mut pending, &label);
            ready.remove(&label);
            unavailable.insert(label.clone());
            if failed_creation {
                if let Some(window) = app.get_webview_window(&label) {
                    let _ = window.destroy();
                }
            }
        }
    }
}

#[cfg(test)]
mod external_open_tests {
    use super::*;

    fn assigned(path: &str, label: &str, notified: bool) -> PendingOpen {
        PendingOpen {
            path: path.into(),
            recipient: Some(label.into()),
            notified,
        }
    }

    #[test]
    fn selection_prefers_main_then_sorted_documents_and_excludes_failed_labels() {
        let labels = ["settings", "doc-b", "main", "doc-a"];
        let mut unavailable = HashSet::new();
        assert_eq!(select_recipient(labels, &unavailable), Some("main"));
        unavailable.insert("main".into());
        assert_eq!(select_recipient(labels, &unavailable), Some("doc-a"));
        unavailable.insert("doc-a".into());
        unavailable.insert("doc-b".into());
        assert_eq!(select_recipient(labels, &unavailable), None);
    }

    #[test]
    fn claims_require_live_notified_assignment_and_consume_one_repeated_path() {
        let mut pending = VecDeque::from([
            assigned("same.png", "main", false),
            assigned("same.png", "main", true),
        ]);
        assert!(!claim_pending(&mut pending, "main", "same.png", false));
        assert!(!claim_pending(&mut pending, "doc-other", "same.png", true));
        assert!(claim_pending(&mut pending, "main", "same.png", true));
        assert_eq!(pending.len(), 1);
        assert!(!claim_pending(&mut pending, "main", "same.png", true));
    }

    #[test]
    fn revoking_a_recipient_unassigns_only_its_requests() {
        let mut pending = VecDeque::from([
            assigned("a.png", "main", true),
            assigned("b.png", "doc-x", true),
        ]);
        revoke_recipient(&mut pending, "main");
        assert!(pending[0].recipient.is_none());
        assert!(!pending[0].notified);
        assert_eq!(pending[1].recipient.as_deref(), Some("doc-x"));
    }
}

#[tauri::command]
fn external_open_ready(
    window: tauri::WebviewWindow,
    state: State<'_, ExternalOpens>,
) -> Result<(), String> {
    state
        .0
        .send(OpenMessage::Ready(window.label().to_owned()))
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn claim_external_open(
    window: tauri::WebviewWindow,
    path: String,
    state: State<'_, ExternalOpens>,
) -> Result<bool, String> {
    let (reply, receiver) = mpsc::channel();
    state
        .0
        .send(OpenMessage::Claim {
            label: window.label().to_owned(),
            path,
            reply,
        })
        .map_err(|e| e.to_string())?;
    tauri::async_runtime::spawn_blocking(move || receiver.recv().map_err(|e| e.to_string()))
        .await
        .map_err(|e| e.to_string())?
}

/// First non-flag argument, made absolute against the launching process's
/// working directory. Windows passes the image path this way when a file
/// association or "Open with" launches us.
fn first_file_arg<I: IntoIterator<Item = String>>(args: I, cwd: &Path) -> Option<String> {
    let arg = args
        .into_iter()
        .skip(1)
        .find(|a| !a.starts_with('-') && !a.is_empty())?;
    let p = Path::new(&arg);
    Some(if p.is_absolute() {
        arg
    } else {
        cwd.join(p).to_string_lossy().into_owned()
    })
}

/* ---------- commands ---------- */

/// Performance test builds only (`--features bench`): the injected test script
/// reports its timings here and the app quits. A no-op in normal builds.
#[tauri::command]
fn bench_done(app: tauri::AppHandle, result: String) {
    #[cfg(feature = "bench")]
    {
        if let Ok(out) = std::env::var("IMGV_BENCH_OUT") {
            let _ = std::fs::write(out, result);
        }
        app.exit(0);
    }
    #[cfg(not(feature = "bench"))]
    let _ = (app, result);
}

#[tauri::command]
fn initial_file(state: State<'_, InitialFile>) -> Option<String> {
    state.0.lock().ok()?.take()
}

/// The native open dialog. Run from Rust so the picked file is granted before
/// the page receives its path; the page has no dialog permission of its own.
#[tauri::command]
async fn pick_image(app: tauri::AppHandle, window: tauri::WebviewWindow) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_parent(&window)
            .add_filter("Images", &IMAGE_EXTS)
            .blocking_pick_file();
        let Some(picked) = picked else { return Ok(None) };
        let path = picked.into_path().map_err(|e| e.to_string())?;
        let path = grant(&app, &path.to_string_lossy())
            .ok_or_else(|| "that is not an image file".to_string())?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Images next to `path` (unsorted; the page sorts them by name), so the
/// frontend can offer next/previous through the folder.
#[tauri::command]
async fn sibling_images(path: String, grants: State<'_, Grants>) -> Result<Vec<String>, String> {
    let file = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        let dir = file.parent().ok_or_else(|| "no parent folder".to_string())?;
        let out = std::fs::read_dir(dir)
            .map_err(|e| e.to_string())?
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let p = entry.path();
                if !is_image_path(&p) {
                    return None;
                }
                // The directory listing already knows the type, so a big
                // folder costs no extra disk call per file. Only a link is
                // followed (`metadata()`), skipping folders and broken links.
                let kind = entry.file_type().ok()?;
                let is_file = if kind.is_symlink() {
                    p.metadata().map(|m| m.is_file()).unwrap_or(false)
                } else {
                    kind.is_file()
                };
                if !is_file {
                    return None;
                }
                Some(p.to_string_lossy().into_owned())
            })
            .collect();
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(serde::Serialize)]
struct ImageInfo {
    size: u64,
    modified: u64,
}

#[tauri::command]
async fn image_info(path: String, grants: State<'_, Grants>) -> Result<ImageInfo, String> {
    let file = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        let meta = std::fs::metadata(&file).map_err(|e| e.to_string())?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        Ok(ImageInfo {
            size: meta.len(),
            modified,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Writes the PNG bytes in the request body as "<name>-dark.png" next to the
/// image named in the `x-path` header. Never overwrites: an existing name gets
/// "-dark-2", "-dark-3", … The source must be an image the user opened.
#[tauri::command]
async fn save_dark_copy(
    request: tauri::ipc::Request<'_>,
    grants: State<'_, Grants>,
) -> Result<String, String> {
    let raw_path = request
        .headers()
        .get("x-path")
        .and_then(|v| v.to_str().ok())
        .map(|v| percent_encoding::percent_decode_str(v).decode_utf8_lossy().into_owned())
        .ok_or_else(|| "missing source path".to_string())?;
    let source = readable(&grants, &raw_path)?;
    let tauri::ipc::InvokeBody::Raw(bytes) = request.body() else {
        return Err("expected raw PNG bytes".into());
    };
    if !bytes.starts_with(&PNG_SIGNATURE) {
        return Err("not PNG data".into());
    }
    let bytes = bytes.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let dir = source.parent().ok_or_else(|| "no parent folder".to_string())?;
        for n in 1..1000 {
            let name = dark_copy_name(&source, n).ok_or_else(|| "bad file name".to_string())?;
            let target = dir.join(name);
            // create_new fails if anything already has this name: never overwrite.
            match std::fs::OpenOptions::new().write(true).create_new(true).open(&target) {
                Ok(mut file) => {
                    if let Err(e) = file.write_all(&bytes).and_then(|_| file.sync_all()) {
                        drop(file);
                        let _ = std::fs::remove_file(&target);
                        return Err(e.to_string());
                    }
                    return Ok(target.to_string_lossy().into_owned());
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.to_string()),
            }
        }
        Err("too many dark copies already".into())
    })
    .await
    .map_err(|e| e.to_string())?
}

// Trackpad pinch on Windows. WebView2 reports a pinch to the page as a
// ctrl+wheel WheelEvent, which the frontend claims to zoom the image. That
// event only exists while pinch zoom is enabled in WebView2, which wry ties to
// `zoom_hotkeys_enabled` and which must be set before the first navigation, so
// every window is built with it on Windows. The browser zoom it also enables
// never fires, because the frontend preventDefault()s ctrl+wheel and ctrl+±/0.
// The frontend mirrors this in openInNewWindow().
const PAGE_RECEIVES_PINCH: bool = cfg!(target_os = "windows");

fn image_mime(path: &Path) -> &'static str {
    match ext_lower(path).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("avif") => "image/avif",
        Some("svg") => "image/svg+xml",
        Some("tif" | "tiff") => "image/tiff",
        Some("heic") => "image/heic",
        Some("heif") => "image/heif",
        _ => "application/octet-stream",
    }
}

/* ---------- TIFF and HEIC on Windows ---------- */

// WebView2 cannot show TIFF or HEIC. Windows' own codecs (WIC) can: TIFF is
// built in, HEIC needs the free "HEIF Image Extensions" from the Store (most
// Windows 11 PCs have it). The first frame is decoded to RGBA and sent to the
// page as a quickly-compressed PNG. macOS WebKit shows both natively.
#[cfg(windows)]
mod wic {
    use std::path::Path;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::GENERIC_READ;
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;

    /// 400 MP (1.6 GB of pixels): far beyond any camera, below what would
    /// risk running a typical PC out of memory.
    const MAX_DECODED_PIXELS: u64 = 400_000_000;

    struct ComGuard(bool);
    impl Drop for ComGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn decode_to_png(path: &Path) -> Result<Vec<u8>, String> {
        let e = |e: windows::core::Error| e.message();
        unsafe {
            // S_OK / S_FALSE must be balanced; a thread already in another
            // apartment (RPC_E_CHANGED_MODE) can still use COM as it is.
            let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e)?;
            let decoder = factory
                .CreateDecoderFromFilename(
                    &HSTRING::from(path.as_os_str()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(e)?;
            let frame = decoder.GetFrame(0).map_err(e)?;
            let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &frame).map_err(e)?;
            let (mut w, mut h) = (0u32, 0u32);
            rgba.GetSize(&mut w, &mut h).map_err(e)?;
            // A huge (or hostile) TIFF/HEIC header could ask for many GB here,
            // and a failed allocation ends the whole app. 4 bytes a pixel.
            if u64::from(w) * u64::from(h) > MAX_DECODED_PIXELS {
                return Err(format!("{w} × {h} is too large to show"));
            }
            let stride = w.checked_mul(4).ok_or("image too wide")?;
            let len = (stride as usize)
                .checked_mul(h as usize)
                .ok_or("image too large")?;
            let mut pixels = vec![0u8; len];
            rgba.CopyPixels(std::ptr::null(), stride, &mut pixels).map_err(e)?;

            let mut out = Vec::with_capacity(len / 3);
            let mut enc = png::Encoder::new(&mut out, w, h);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_compression(png::Compression::Fast);
            enc.set_filter(png::FilterType::Up);
            enc.write_header()
                .and_then(|mut wr| wr.write_image_data(&pixels))
                .map_err(|e| e.to_string())?;
            Ok(out)
        }
    }

    /// A screen-sized copy of a big image, for the page to show at once while
    /// it decodes the full image (which zooming needs) in the background.
    pub struct Preview {
        /// The full image's size.
        pub width: u32,
        pub height: u32,
        /// A JPEG, or a PNG when the image may be transparent.
        pub bytes: Vec<u8>,
    }

    fn may_have_alpha(format: &windows::core::GUID) -> bool {
        [
            GUID_WICPixelFormat32bppBGRA,
            GUID_WICPixelFormat32bppRGBA,
            GUID_WICPixelFormat32bppPBGRA,
            GUID_WICPixelFormat32bppPRGBA,
            GUID_WICPixelFormat64bppRGBA,
            GUID_WICPixelFormat64bppBGRA,
            GUID_WICPixelFormat64bppPRGBA,
            GUID_WICPixelFormat64bppPBGRA,
            GUID_WICPixelFormat128bppRGBAFloat,
            GUID_WICPixelFormat128bppPRGBAFloat,
            GUID_WICPixelFormat64bppRGBAHalf,
            GUID_WICPixelFormat8bppIndexed,
            GUID_WICPixelFormat4bppIndexed,
            GUID_WICPixelFormat2bppIndexed,
            GUID_WICPixelFormat1bppIndexed,
        ]
        .contains(format)
    }

    unsafe fn encode_jpeg(factory: &IWICImagingFactory, source: &IWICBitmapSource) -> windows::core::Result<Vec<u8>> {
        use windows::Win32::System::Com::STREAM_SEEK_CUR;
        let (mut w, mut h) = (0u32, 0u32);
        source.GetSize(&mut w, &mut h)?;
        let pixels = WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, source)?;
        // A JPEG of these pixels is far smaller than the pixels themselves.
        let buf = vec![0u8; w as usize * h as usize * 3 + 65536];
        let stream = factory.CreateStream()?;
        stream.InitializeFromMemory(&buf)?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let mut frame = None;
        let mut options = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_FAIL))?;
        frame.Initialize(options.as_ref())?;
        frame.SetSize(w, h)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        frame.WriteSource(&pixels, std::ptr::null())?;
        frame.Commit()?;
        encoder.Commit()?;
        let mut len = 0u64;
        stream.Seek(0, STREAM_SEEK_CUR, Some(&mut len))?;
        // The stream wrote into `buf` through the pointer it was given.
        let mut out = buf;
        out.truncate(len as usize);
        Ok(out)
    }

    /// The frame decoded by the codec itself at the smallest size it can
    /// (1/2, 1/4 or 1/8, where the codec offers it) that is still at least 80% of `tw` × `th`,
    /// which skips much of the decoding work. A preview a little under the
    /// window's size is fine: the full image follows within moments. None when
    /// the codec cannot scale.
    unsafe fn native_scaled(
        factory: &IWICImagingFactory,
        frame: &IWICBitmapFrameDecode,
        w: u32,
        h: u32,
        tw: u32,
        th: u32,
    ) -> Option<IWICBitmapSource> {
        let transform: IWICBitmapSourceTransform = windows::core::Interface::cast(frame).ok()?;
        let (sw, sh) = [8u32, 4, 2]
            .into_iter()
            .map(|d| (w.div_ceil(d), h.div_ceil(d)))
            .find(|&(sw, sh)| sw * 5 >= tw * 4 && sh * 5 >= th * 4)?;
        let (mut cw, mut ch) = (sw, sh);
        transform.GetClosestSize(&mut cw, &mut ch).ok()?;
        if cw * 5 < tw * 4 || ch * 5 < th * 4 || cw >= w {
            return None;
        }
        let mut format = frame.GetPixelFormat().ok()?;
        transform.GetClosestPixelFormat(&mut format).ok()?;
        let bpp = if format == GUID_WICPixelFormat8bppGray {
            1
        } else if format == GUID_WICPixelFormat24bppBGR {
            3
        } else {
            return None;
        };
        let stride = (cw * bpp).next_multiple_of(4);
        let mut buf = vec![0u8; stride as usize * ch as usize];
        transform
            .CopyPixels(std::ptr::null(), cw, ch, &format, WICBitmapTransformRotate0, stride, &mut buf)
            .ok()?;
        let bitmap = factory.CreateBitmapFromMemory(cw, ch, &format, stride, &buf).ok()?;
        windows::core::Interface::cast(&bitmap).ok()
    }

    /// A copy of the image at `path` that fits in `max_w` × `max_h` (the
    /// window), or None when the image is no bigger than that. Like
    /// `decode_to_png` it shows the stored pixels as they are (no rotation or
    /// colour profile), so the full image that replaces it looks the same.
    pub fn preview(path: &Path, max_w: u32, max_h: u32) -> Result<Option<Preview>, String> {
        let e = |e: windows::core::Error| e.message();
        unsafe {
            let _com = ComGuard(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(e)?;
            let decoder = factory
                .CreateDecoderFromFilename(
                    &HSTRING::from(path.as_os_str()),
                    None,
                    GENERIC_READ,
                    WICDecodeMetadataCacheOnDemand,
                )
                .map_err(e)?;
            let frame = decoder.GetFrame(0).map_err(e)?;
            let (mut w, mut h) = (0u32, 0u32);
            frame.GetSize(&mut w, &mut h).map_err(e)?;
            if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_DECODED_PIXELS {
                return Ok(None);
            }
            let fit = (f64::from(max_w) / f64::from(w)).min(f64::from(max_h) / f64::from(h));
            if fit >= 1.0 {
                return Ok(None);
            }
            let tw = ((f64::from(w) * fit).round() as u32).max(1);
            let th = ((f64::from(h) * fit).round() as u32).max(1);
            let mut source = match native_scaled(&factory, &frame, w, h, tw, th) {
                Some(s) => s,
                None => windows::core::Interface::cast(&frame).map_err(e)?,
            };
            let (mut sw, mut sh) = (0u32, 0u32);
            source.GetSize(&mut sw, &mut sh).map_err(e)?;
            if sw > tw {
                let scaler = factory.CreateBitmapScaler().map_err(e)?;
                scaler.Initialize(&source, tw, th, WICBitmapInterpolationModeFant).map_err(e)?;
                source = windows::core::Interface::cast(&scaler).map_err(e)?;
            }
            let alpha = frame.GetPixelFormat().map_or(true, |f| may_have_alpha(&f));
            let bytes = if alpha {
                let rgba = WICConvertBitmapSource(&GUID_WICPixelFormat32bppRGBA, &source).map_err(e)?;
                let (mut ow, mut oh) = (0u32, 0u32);
                rgba.GetSize(&mut ow, &mut oh).map_err(e)?;
                let mut pixels = vec![0u8; ow as usize * oh as usize * 4];
                rgba.CopyPixels(std::ptr::null(), ow * 4, &mut pixels).map_err(e)?;
                let mut out = Vec::new();
                let mut enc = png::Encoder::new(&mut out, ow, oh);
                enc.set_color(png::ColorType::Rgba);
                enc.set_depth(png::BitDepth::Eight);
                enc.set_compression(png::Compression::Fast);
                enc.write_header()
                    .and_then(|mut wr| wr.write_image_data(&pixels))
                    .map_err(|e| e.to_string())?;
                out
            } else {
                encode_jpeg(&factory, &source).map_err(e)?
            };
            Ok(Some(Preview { width: w, height: h, bytes }))
        }
    }
}

/// A quick copy of a big image to show while the page decodes the full one:
/// 8 bytes of the full image's width and height (little-endian u32s), then the
/// encoded copy. A JPEG gives the small copy stored inside it (`embedded`);
/// a TIFF or HEIC a window-sized one made by Windows (`wic::preview`). Empty
/// when there is none. (Decoding a JPEG preview with Windows was tried and
/// saved nothing: the page decodes a JPEG about as fast as Windows does.)
#[tauri::command]
async fn preview_image(
    path: String,
    max_w: u32,
    max_h: u32,
    grants: State<'_, Grants>,
) -> Result<tauri::ipc::Response, String> {
    let file = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        if ext_lower(&file).is_some_and(|x| x == "jpg" || x == "jpeg") {
            let out = match embedded::jpeg_preview(&file) {
                Some(p) => [&p.width.to_le_bytes()[..], &p.height.to_le_bytes(), &p.bytes].concat(),
                None => Vec::new(),
            };
            return Ok(tauri::ipc::Response::new(out));
        }
        #[cfg(windows)]
        {
            if !ext_lower(&file).is_some_and(|x| DECODED_EXTS.contains(&x.as_str())) {
                return Ok(tauri::ipc::Response::new(Vec::new()));
            }
            let (max_w, max_h) = (max_w.clamp(64, 16384), max_h.clamp(64, 16384));
            let out = match wic::preview(&file, max_w, max_h) {
                Ok(Some(p)) => {
                    let mut out = Vec::with_capacity(p.bytes.len() + 8);
                    out.extend_from_slice(&p.width.to_le_bytes());
                    out.extend_from_slice(&p.height.to_le_bytes());
                    out.extend_from_slice(&p.bytes);
                    out
                }
                // No preview is never an error: the page shows the image itself.
                _ => Vec::new(),
            };
            Ok(tauri::ipc::Response::new(out))
        }
        #[cfg(not(windows))]
        {
            let _ = (file, max_w, max_h);
            Ok(tauri::ipc::Response::new(Vec::new()))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// The bytes the page gets for an image, and their MIME type.
fn image_bytes(path: &Path) -> Result<(Vec<u8>, &'static str), String> {
    #[cfg(windows)]
    if ext_lower(path).is_some_and(|x| DECODED_EXTS.contains(&x.as_str())) {
        return wic::decode_to_png(path).map(|b| (b, "image/png"));
    }
    std::fs::read(path)
        .map(|b| (b, image_mime(path)))
        .map_err(|e| e.to_string())
}

/* ---------- updates: only when the user asks (or turned on the check at start) ---------- */

/// The update found by the last check, kept for install_update.
struct PendingUpdate(Mutex<Option<tauri_plugin_updater::Update>>);

/// Asks GitHub for the latest release (the only network request the app
/// makes). The newer version's number, or None when this one is the latest.
#[tauri::command]
async fn check_update(
    app: tauri::AppHandle,
    pending: State<'_, PendingUpdate>,
) -> Result<Option<String>, String> {
    use tauri_plugin_updater::UpdaterExt;
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    let version = update.as_ref().map(|u| u.version.clone());
    *pending.0.lock().unwrap_or_else(|p| p.into_inner()) = update;
    Ok(version)
}

/// Downloads the update found by check_update (its signature is checked
/// against the public key in tauri.conf.json), installs it and restarts.
#[tauri::command]
async fn install_update(app: tauri::AppHandle, pending: State<'_, PendingUpdate>) -> Result<(), String> {
    let update = pending
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .take()
        .ok_or("no update to install")?;
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    app.restart();
}

/* ---------- file actions: delete, rename, show in folder, open with ---------- */

/// Moves an opened image (or one beside it) to the Recycle Bin / Trash.
#[tauri::command]
async fn delete_image(path: String, grants: State<'_, Grants>) -> Result<(), String> {
    let file = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        trash::delete(&file).map_err(|e| format!("could not move it to the Recycle Bin: {e}"))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Puts the most recently deleted file that lived at `file` back there.
#[cfg(windows)]
fn restore_file(file: &Path) -> Result<(), String> {
    let key = path_key(file);
    let item = trash::os_limited::list()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|i| path_key(&i.original_path()) == key)
        .max_by_key(|i| i.time_deleted)
        .ok_or_else(|| "it is no longer in the Recycle Bin".to_string())?;
    trash::os_limited::restore_all([item]).map_err(|e| match e {
        trash::Error::RestoreCollision { .. } => "a file with that name is back in the folder".to_string(),
        e => e.to_string(),
    })
}

/// Undo for delete_image. Windows only (macOS has no API for it).
#[tauri::command]
async fn restore_image(path: String, grants: State<'_, Grants>) -> Result<(), String> {
    let file = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        return restore_file(&file);
        #[cfg(not(windows))]
        {
            let _ = file;
            Err("undo is not available on this system".to_string())
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Why `name` cannot be a new file name for `source`, or None if it can.
/// The extension must stay the same: renaming does not convert the image.
fn rename_problem(source: &Path, name: &str) -> Option<String> {
    if name.trim().is_empty() || name.trim_end_matches('.').trim().is_empty() {
        return Some("Type a name".into());
    }
    if name.chars().any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control()) {
        return Some(r#"A file name can't contain \ / : * ? " < > |"#.into());
    }
    if name.ends_with(' ') || name.ends_with('.') || name.starts_with(' ') {
        return Some("A file name can't start with a space or end with a space or dot".into());
    }
    // Device names Windows won't use for a file, even with an ending ("NUL.png").
    let device = name.split('.').next().unwrap_or("").trim_end().to_ascii_lowercase();
    let numbered = |p: &str| {
        device.strip_prefix(p).is_some_and(|n| {
            n.len() == 1 && n.chars().all(|c| c.is_ascii_digit())
                || matches!(n, "¹" | "²" | "³")
        })
    };
    if matches!(device.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt") {
        return Some(format!("Windows keeps the name {} for itself", device.to_uppercase()));
    }
    let new_ext = ext_lower(Path::new(name));
    if new_ext.is_none() || new_ext != ext_lower(source) {
        return Some("Keep the same file type ending".into());
    }
    None
}

/// Renames `source` to `new_name` in the same folder, never replacing
/// another file. Returns the new path.
fn rename_file(source: &Path, new_name: &str) -> Result<PathBuf, String> {
    if let Some(problem) = rename_problem(source, new_name) {
        return Err(problem);
    }
    let target = source.parent().ok_or("no parent folder")?.join(new_name);
    // A case-only change ("a.png" -> "A.png"): the "existing" target is the
    // source itself. macOS disks ignore case too, but path_key doesn't there.
    #[cfg(windows)]
    let same_file = path_key(&target) == path_key(source);
    #[cfg(unix)]
    let same_file = {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(source), std::fs::metadata(&target)) {
            (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
            _ => false,
        }
    };
    if target.exists() && !same_file {
        return Err(format!("There is already a file called {new_name} here"));
    }
    #[cfg(windows)]
    unsafe {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
        // No MOVEFILE_REPLACE_EXISTING: fails rather than overwrite.
        MoveFileExW(
            &HSTRING::from(source.as_os_str()),
            &HSTRING::from(target.as_os_str()),
            MOVE_FILE_FLAGS(0),
        )
        .map_err(|e| e.message())?;
    }
    #[cfg(not(windows))]
    if same_file {
        std::fs::rename(source, &target).map_err(|e| e.to_string())?;
    } else {
        // rename() would silently replace a file created after the check
        // above. A hard link fails if the name is taken, so link, then drop
        // the old name. Disks without hard links (FAT, exFAT) fall back.
        match std::fs::hard_link(source, &target) {
            Ok(()) => {
                if let Err(e) = std::fs::remove_file(source) {
                    let _ = std::fs::remove_file(&target);
                    return Err(e.to_string());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(format!("There is already a file called {new_name} here"));
            }
            Err(_) => std::fs::rename(source, &target).map_err(|e| e.to_string())?,
        }
    }
    Ok(target)
}

/// Renames an opened image within its folder (same folder and file type, so
/// the new name is readable under the same grant).
#[tauri::command]
async fn rename_image(path: String, new_name: String, grants: State<'_, Grants>) -> Result<String, String> {
    let source = readable(&grants, &path)?;
    tauri::async_runtime::spawn_blocking(move || {
        rename_file(&source, &new_name).map(|p| p.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Opens the folder in File Explorer (Finder, …) with the image selected.
#[tauri::command]
fn show_in_folder(path: String, grants: State<'_, Grants>) -> Result<(), String> {
    let file = readable(&grants, &path)?;
    let mut cmd;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // explorer wants /select,"path" as one argument with the quotes
        // inside; Windows paths cannot contain a quote.
        cmd = std::process::Command::new("explorer.exe");
        cmd.raw_arg(format!("/select,\"{}\"", file.display()));
    }
    #[cfg(target_os = "macos")]
    {
        cmd = std::process::Command::new("open");
        cmd.arg("-R").arg(&file);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        cmd = std::process::Command::new("xdg-open");
        cmd.arg(file.parent().ok_or("no parent folder")?);
    }
    cmd.spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Windows' own "How do you want to open this file?" picker.
#[tauri::command]
fn open_with(path: String, grants: State<'_, Grants>) -> Result<(), String> {
    let file = readable(&grants, &path)?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // OpenAs_RunDLL takes the rest of the line, unquoted, as the path.
        std::process::Command::new("rundll32.exe")
            .raw_arg(format!("shell32.dll,OpenAs_RunDLL {}", file.display()))
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(not(windows))]
    {
        let _ = file;
        Err("not available on this system".into())
    }
}

/// The `asset` scheme, served by hand instead of Tauri's built-in asset
/// protocol: only images in granted folders, checked lexically before any
/// filesystem access. Same scheme name, so convertFileSrc() and the CSP match.
fn asset_response(uri_path: &str, grants: &Grants) -> tauri::http::Response<Vec<u8>> {
    let status = |code: u16| {
        tauri::http::Response::builder()
            .status(code)
            .body(Vec::new())
            .expect("static response is valid")
    };
    let raw = percent_encoding::percent_decode_str(uri_path.trim_start_matches('/'))
        .decode_utf8_lossy()
        .into_owned();
    let Ok(path) = readable(grants, &raw) else {
        return status(403);
    };
    match image_bytes(&path) {
        Ok((bytes, mime)) => tauri::http::Response::builder()
            .header("Content-Type", mime)
            // The page draws images into a canvas for copy and "save dark
            // copy"; without this the canvas would be tainted.
            .header("Access-Control-Allow-Origin", "*")
            // An SVG is a document that could hold scripts. Shown through
            // <img> they never run; this also stops them if it were ever
            // opened directly.
            .header("Content-Security-Policy", "default-src 'none'; style-src 'unsafe-inline'; img-src data:")
            .body(bytes)
            .expect("image response is valid"),
        Err(_) => status(404),
    }
}

fn queue_open(app: &tauri::AppHandle, path: String) {
    // Grant first, so the receiving window can read it. Non-images are ignored.
    let Some(path) = grant(app, &path) else { return };
    if let Err(error) = app
        .state::<ExternalOpens>()
        .0
        .send(OpenMessage::Open(Some(path.to_string_lossy().into_owned())))
    {
        eprintln!("could not queue external file open: {error}");
    }
}

fn main() {
    let cwd = std::env::current_dir().unwrap_or_default();
    let initial = first_file_arg(std::env::args(), &cwd);
    let (open_sender, open_receiver) = mpsc::channel();
    let grants = Grants(Mutex::new(GrantSet::default()));
    let initial = initial.and_then(|p| {
        grants
            .0
            .lock()
            .ok()?
            .grant(&p)
            .map(|p| p.to_string_lossy().into_owned())
    });

    tauri::Builder::default()
        .manage(ExternalOpens(open_sender))
        .manage(grants)
        // Must be registered first: a second launch forwards its argv here
        // instead of opening a second process.
        .plugin(tauri_plugin_single_instance::init(|app, argv, cwd| {
            match first_file_arg(argv, Path::new(&cwd)) {
                Some(path) => queue_open(app, path),
                None => {
                    let _ = app.state::<ExternalOpens>().0.send(OpenMessage::Open(None));
                }
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PendingUpdate(Mutex::new(None)))
        .plugin(tauri_plugin_window_state::Builder::default().build())
        .register_asynchronous_uri_scheme_protocol("asset", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let uri_path = request.uri().path().to_owned();
            tauri::async_runtime::spawn_blocking(move || {
                responder.respond(asset_response(&uri_path, &app.state::<Grants>()));
            });
        })
        .on_window_event(|window, event| {
            match event {
                // Dropped files are granted here, before the page hears about
                // them, then handed over as "dropped-files". The page ignores
                // Tauri's own tauri://drag-drop paths for opening.
                tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) => {
                    let app = window.app_handle();
                    let granted: Vec<String> = paths
                        .iter()
                        .filter_map(|p| grant(app, &p.to_string_lossy()))
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    let _ = app.emit_to(
                        tauri::EventTarget::webview_window(window.label()),
                        "dropped-files",
                        granted,
                    );
                }
                tauri::WindowEvent::Destroyed => {
                    if let Some(next) = external_recipient(
                        window.app_handle(),
                        &HashSet::from([window.label().to_owned()]),
                    ) {
                        focus_recipient(&next);
                    }
                    let _ = window
                        .state::<ExternalOpens>()
                        .0
                        .send(OpenMessage::Destroyed(window.label().to_owned()));
                }
                _ => {}
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || route_external_opens(handle, open_receiver));

            // The main window is `create: false` in tauri.conf.json so it can be
            // built here with pinch enabled. See PAGE_RECEIVES_PINCH.
            let config = app
                .config()
                .app
                .windows
                .iter()
                .find(|w| w.label == "main")
                .ok_or("tauri.conf.json has no main window")?
                .clone();
            // Launched with an image: put it in the page's address, so the
            // page can start loading it before its own script has even run
            // (startup.js). It is already granted, above.
            let mut config = config;
            if let Some(path) = app.state::<InitialFile>().0.lock().ok().and_then(|f| f.clone()) {
                let mut url = tauri::Url::parse("https://localhost/index.html").expect("static base URL is valid");
                url.query_pairs_mut().append_pair("file", &path);
                config.url = tauri::WebviewUrl::App(format!("index.html?{}", url.query().unwrap_or_default()).into());
            }
            tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?
                .zoom_hotkeys_enabled(PAGE_RECEIVES_PINCH)
                .build()?;
            Ok(())
        })
        .manage(InitialFile(Mutex::new(initial)))
        .invoke_handler(tauri::generate_handler![
            initial_file,
            pick_image,
            sibling_images,
            image_info,
            save_dark_copy,
            external_open_ready,
            claim_external_open,
            delete_image,
            restore_image,
            rename_image,
            show_in_folder,
            open_with,
            preview_image,
            check_update,
            install_update,
            bench_done
        ])
        .build(tauri::generate_context!())
        .expect("failed to start Image Viewer")
        .run(|_app, _event| {
            // macOS never passes a double-clicked image as an argument: it
            // arrives as an Apple Event and goes through the same router.
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { urls } = _event {
                for path in urls.into_iter().filter_map(|url| url.to_file_path().ok()) {
                    queue_open(_app, path.to_string_lossy().into_owned());
                }
            }
        });
}
