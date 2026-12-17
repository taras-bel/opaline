//! Local files as prompt attachments.
//!
//! The V2 API accepts a file attachment whose `uri` is a `file:` URL on the
//! server, a `data:` URL, or a media ref, up to 20 MB. The GUI runs next to
//! the user's files but not necessarily next to the server's filesystem, so
//! inline `data:` URLs are the portable choice: the bytes travel with the
//! request instead of naming a path only one side can read.

use anyhow::{bail, Result};
use base64::Engine;
use std::path::Path;

/// Server-side limit for one attachment (see PromptInput.FileAttachment).
pub const MAX_ATTACHMENT_BYTES: usize = 20 * 1024 * 1024;

/// One attachment ready to be sent with a prompt.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptFile {
    /// `data:` URL with the file bytes.
    pub uri: String,
    /// Display name (file name).
    pub name: String,
    pub mime: String,
    pub bytes: usize,
}

/// MIME type by file extension; `application/octet-stream` when unknown.
pub fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "md" => "text/markdown",
        "json" => "application/json",
        "toml" => "application/toml",
        "yaml" | "yml" => "application/yaml",
        "xml" => "application/xml",
        "csv" => "text/csv",
        "rs" => "text/rust",
        "ts" => "text/typescript",
        "tsx" => "text/typescript",
        "js" => "text/javascript",
        "py" => "text/x-python",
        "go" => "text/x-go",
        "c" => "text/x-c",
        "h" => "text/x-c",
        "cpp" | "cc" | "hpp" => "text/x-c++",
        "cs" => "text/x-csharp",
        "fs" => "text/x-fsharp",
        "s" | "asm" => "text/x-asm",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// Split an inline `data:<mime>;base64,<payload>` URL.
pub fn decode_data_url(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.strip_prefix("data:")?;
    let (mime, payload) = rest.split_once(";base64,")?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(payload).ok()?;
    Some((mime.to_string(), bytes))
}

impl PromptFile {
    /// Read a local file into an inline attachment. Fails for files above the
    /// server's 20 MB limit rather than letting the request be rejected later.
    pub fn from_path(path: &Path) -> Result<Self> {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            bail!("{} is not a file", path.display());
        }
        let bytes = meta.len() as usize;
        if bytes > MAX_ATTACHMENT_BYTES {
            bail!(
                "{} is {} bytes, over the {} byte attachment limit",
                path.display(),
                bytes,
                MAX_ATTACHMENT_BYTES
            );
        }
        let data = std::fs::read(path)?;
        let mime = mime_for(path).to_string();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&data);
        Ok(Self {
            uri: format!("data:{mime};base64,{encoded}"),
            name: path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file")
                .to_string(),
            mime,
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file(name: &str, data: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("opaline-media-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(data).unwrap();
        p
    }

    #[test]
    fn mime_by_extension() {
        assert_eq!(mime_for(Path::new("a/b/x.PNG")), "image/png");
        assert_eq!(mime_for(Path::new("x.jpeg")), "image/jpeg");
        assert_eq!(mime_for(Path::new("x.rs")), "text/rust");
        assert_eq!(mime_for(Path::new("x.unknownext")), "application/octet-stream");
        assert_eq!(mime_for(Path::new("noext")), "application/octet-stream");
    }

    #[test]
    fn file_becomes_data_url() {
        let p = temp_file("hello.txt", b"hi");
        let f = PromptFile::from_path(&p).unwrap();
        assert_eq!(f.name, "hello.txt");
        assert_eq!(f.mime, "text/plain");
        assert_eq!(f.bytes, 2);
        assert_eq!(f.uri, "data:text/plain;base64,aGk=");
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn data_urls_decode() {
        let (mime, bytes) = decode_data_url("data:text/plain;base64,aGk=").unwrap();
        assert_eq!(mime, "text/plain");
        assert_eq!(bytes, b"hi");
        assert!(decode_data_url("file:///x").is_none());
        assert!(decode_data_url("data:text/plain,plain").is_none());
        assert!(decode_data_url("data:text/plain;base64,!!!").is_none());
    }

    #[test]
    fn missing_and_directory_paths_fail() {
        assert!(PromptFile::from_path(Path::new("does-not-exist-42.png")).is_err());
        assert!(PromptFile::from_path(&std::env::temp_dir()).is_err());
    }
}
