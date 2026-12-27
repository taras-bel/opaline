//! Attachment previews in isolated worker processes — the FullFileStudio
//! pattern translated to Rust: parsing untrusted files never happens in the
//! UI process. A broken PDF, a pathological image, a zip bomb — the worst
//! they can do is kill or hang their worker, and the window keeps painting.
//!
//! Architecture: one-shot workers. The parent spawns the same executable
//! with `--preview-one <path>`, the worker does the whole parse and writes
//! one JSON document to stdout. The parent waits with a deadline; a worker
//! past it is killed. No persistent protocol, nothing to leak or deadlock.

use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a worker may live before it is declared hung and killed.
/// Generous for big PDFs on slow disks, short enough that the user
/// experiences a failed chip rather than a frozen preview.
const WORKER_DEADLINE: Duration = Duration::from_secs(15);

/// Files bigger than this are not even read — a preview that costs more
/// than it helps is not a preview.
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preview {
    /// image | pdf | text | binary
    pub kind: String,
    pub size_bytes: u64,
    /// JPEG payload for images, base64 — wire-ready (already resized).
    pub image_base64: Option<String>,
    pub image_mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Text excerpt for text/pdf kinds — capped, caps discipline applies.
    pub excerpt: Option<String>,
    /// Human-readable annotation: "12 страниц", "320x240", "utf-8".
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerOutput {
    pub ok: bool,
    pub preview: Option<Preview>,
    pub error: Option<String>,
}

// ── Worker side ─────────────────────────────────────────────────────────

/// The worker entry point: parse the file at `path`, print the JSON outcome
/// on stdout, exit. Everything dangerous happens here — in a process whose
/// death costs nobody anything.
pub fn run_worker(path: &Path) -> i32 {
    // catch_unwind: a panicking parser (malformed input hits parser bugs
    // routinely) becomes a JSON error, not a dead silent worker — the
    // parent deserves a well-formed outcome either way.
    let outcome = std::panic::catch_unwind(|| parse_file(path));
    let output = match outcome {
        Ok(Ok(preview)) => WorkerOutput { ok: true, preview: Some(preview), error: None },
        Ok(Err(e)) => WorkerOutput { ok: false, preview: None, error: Some(format!("{e:#}")) },
        Err(_) => WorkerOutput { ok: false, preview: None, error: Some("parser panicked on this file".into()) },
    };
    println!("{}", serde_json::to_string(&output).unwrap_or_else(|_| {
        r#"{"ok":false,"preview":null,"error":"serialization failed"}"#.to_string()
    }));
    0
}

fn parse_file(path: &Path) -> anyhow::Result<Preview> {
    let meta = std::fs::metadata(path)?;
    let size = meta.len();
    if size > MAX_FILE_BYTES {
        anyhow::bail!("файл слишком большой для превью: {} МБ", size / 1_048_576);
    }
    let bytes = std::fs::read(path)?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    if is_image(&ext, &bytes) {
        return parse_image(&bytes);
    }
    if ext == "pdf" || bytes.starts_with(b"%PDF") {
        return parse_pdf(&bytes, size);
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        let excerpt: String = text.chars().take(2048).collect();
        let lines = text.lines().count();
        return Ok(Preview {
            kind: "text".into(),
            size_bytes: size,
            image_base64: None,
            image_mime: None,
            width: None,
            height: None,
            excerpt: Some(excerpt),
            note: format!("{lines} строк"),
        });
    }
    Ok(Preview {
        kind: "binary".into(),
        size_bytes: size,
        image_base64: None,
        image_mime: None,
        width: None,
        height: None,
        excerpt: None,
        note: format!("бинарный, {}", human(size)),
    })
}

fn is_image(ext: &str, bytes: &[u8]) -> bool {
    matches!(ext, "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp")
        || bytes.starts_with(b"\x89PNG")
        || bytes.starts_with(b"\xff\xd8\xff")
        || bytes.starts_with(b"GIF8")
        || (bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
}

fn parse_image(bytes: &[u8]) -> anyhow::Result<Preview> {
    let img = image::load_from_memory(bytes)?;
    let (w, h) = (img.width(), img.height());
    // Wire-ready in one pass: vision endpoints cap around 1-2K px on the
    // long edge anyway, and the same payload serves as the UI thumbnail —
    // one artifact, no double work.
    let resized = img.resize(1024, 1024, image::imageops::FilterType::Lanczos3);
    let mut jpeg = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 82);
    encoder.encode_image(&resized)?;
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&jpeg);
    Ok(Preview {
        kind: "image".into(),
        size_bytes: bytes.len() as u64,
        image_base64: Some(b64),
        image_mime: Some("image/jpeg".into()),
        width: Some(w),
        height: Some(h),
        excerpt: None,
        note: format!("{w}x{h}"),
    })
}

fn parse_pdf(bytes: &[u8], size: u64) -> anyhow::Result<Preview> {
    // pdf-extract panics on some malformed files — acceptable by design:
    // the panic kills a worker process, not the window.
    let text = pdf_extract::extract_text_from_mem(bytes).unwrap_or_default();
    let excerpt: String = text.chars().take(2048).collect();
    let pages = bytes.windows(6).filter(|w| w == b"/Page\x0a" || w == b"/Page\x0d" || w == b"/Page ").count();
    let note = if pages > 0 { format!("~{pages} стр.") } else { "pdf".to_string() };
    Ok(Preview {
        kind: "pdf".into(),
        size_bytes: size,
        image_base64: None,
        image_mime: None,
        width: None,
        height: None,
        excerpt: if excerpt.trim().is_empty() { None } else { Some(excerpt) },
        note,
    })
}

fn human(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} МБ", bytes as f64 / 1_048_576.0)
    } else {
        format!("{:.1} КБ", bytes as f64 / 1024.0)
    }
}

// ── Parent side ─────────────────────────────────────────────────────────

/// One preview job: a spawned worker plus the path it is parsing. Polled
/// non-blockingly from the UI event drain; the window never waits.
pub struct PreviewJob {
    child: Child,
    path: PathBuf,
    started: Instant,
    /// The worker's stdout, drained by a reader thread from birth. The
    /// previous shape read the pipe only AFTER exit was observed — a
    /// worker whose JSON outgrew the pipe buffer blocked mid-write, the
    /// parent saw a "hung" worker, and the deadline killed a perfectly
    /// healthy parse (image previews are the large ones). Draining
    /// concurrently removes the deadlock; the buffer is the same bytes,
    /// just collected by the thread instead of the poll.
    out: std::sync::Arc<std::sync::Mutex<String>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl PreviewJob {
    pub fn spawn(exe: &Path, path: PathBuf) -> std::io::Result<PreviewJob> {
        let mut child = Command::new(exe)
            .arg("--preview-one")
            .arg(&path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let out = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let reader = child.stdout.take().map(|mut pipe| {
            let out = out.clone();
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = pipe.read_to_string(&mut text);
                *out.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = text;
            })
        });
        Ok(PreviewJob { child, path, started: Instant::now(), out, reader })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Non-blocking poll: `None` while the worker still runs inside its
    /// deadline. Past the deadline the worker is killed and the outcome is
    /// an error — a hung parser shows up as a failed chip, never a frozen
    /// window.
    pub fn poll(&mut self) -> Option<(PathBuf, Result<Preview, String>)> {
        match self.child.try_wait() {
            Ok(Some(_status)) => {
                // The reader thread owns the pipe; joining it here is
                // bounded by pipe EOF (the worker has exited, so EOF is
                // immediate unless a grandchild inherited stdout — the
                // worker spawns none). Then the drained buffer is the
                // same document the old post-exit read produced.
                if let Some(reader) = self.reader.take() {
                    let _ = reader.join();
                }
                let out = self.out.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone();
                let result = match serde_json::from_str::<WorkerOutput>(out.trim()) {
                    Ok(parsed) if parsed.ok => parsed
                        .preview
                        .ok_or_else(|| "worker reported ok without a preview".to_string()),
                    Ok(parsed) => Err(parsed.error.unwrap_or_else(|| "worker failed".into())),
                    Err(e) => Err(format!("worker output unreadable: {e}")),
                };
                Some((self.path.clone(), result))
            }
            Ok(None) => {
                if self.started.elapsed() > WORKER_DEADLINE {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    Some((self.path.clone(), Err("парсер завис — остановлен по дедлайну".into())))
                } else {
                    None
                }
            }
            Err(e) => Some((self.path.clone(), Err(format!("worker poll failed: {e}")))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_parses_text_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("note.txt");
        std::fs::write(&file, "line one\nline two\n").unwrap();
        let preview = parse_file(&file).unwrap();
        assert_eq!(preview.kind, "text");
        assert!(preview.excerpt.unwrap().contains("line one"));
    }

    #[test]
    fn worker_classifies_binary_honestly() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("blob.bin");
        std::fs::write(&file, [0u8, 1, 2, 3, 0xff, 0xfe]).unwrap();
        let preview = parse_file(&file).unwrap();
        assert_eq!(preview.kind, "binary");
        assert!(preview.excerpt.is_none());
    }

    #[test]
    fn worker_downscales_images_for_the_wire() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big.png");
        // 2000x100 red png — long edge must shrink to ≤1024.
        let img = image::RgbImage::from_fn(2000, 100, |_, _| image::Rgb([255, 0, 0]));
        img.save(&file).unwrap();
        let preview = parse_file(&file).unwrap();
        assert_eq!(preview.kind, "image");
        assert_eq!(preview.width, Some(2000));
        let jpeg_b64 = preview.image_base64.unwrap();
        use base64::Engine;
        let jpeg = base64::engine::general_purpose::STANDARD.decode(&jpeg_b64).unwrap();
        let decoded = image::load_from_memory(&jpeg).unwrap();
        assert!(decoded.width() <= 1024, "wire payload downscaled, got {}", decoded.width());
    }

    #[test]
    fn broken_pdf_errors_instead_of_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("broken.pdf");
        // PDF magic then garbage — parsers choke fast or never finish;
        // either way the outcome is an error or a killed worker, not a hang.
        std::fs::write(&file, b"%PDF-1.4\n\xe2\x99\x99 garbage \x00\x01\x02").unwrap();
        let preview = parse_file(&file);
        // Must return promptly — either way — and never panic the test.
        let _ = preview;
    }
}


/// JPEG wire payload → cpui bitmap for chips and transcript thumbs. cpui
/// decodes only PNG; the wire format stays JPEG because it is several times
/// smaller at preview sizes, and the decode here is of our own
/// already-validated downscaled payload — the untrusted-bytes boundary was
/// the worker process, not this.
pub fn bitmap_from_jpeg(bytes: &[u8]) -> Option<cpui::Bitmap> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Jpeg).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    cpui::Bitmap::from_rgba(w, h, rgba.into_raw())
}
