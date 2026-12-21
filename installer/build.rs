//! Packs the repo's studios/ content (design systems, templates — 34K of
//! markdown the desktop resolves at runtime) into a generated Rust table
//! of (path, bytes) pairs. include_bytes! with absolute paths keeps this
//! free of any archive format and any archive crate.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    // Canonicalized absolute: include_bytes! in the generated file resolves
    // relative to OUT_DIR, so anything but an absolute path is a silent miss.
    let root = Path::new("../studios").canonicalize().expect("../studios must exist — the installer embeds it");
    // Windows canonicalize returns \\?\ UNC paths — legal but brittle as a
    // source string; strip the prefix, the plain absolute path is equivalent.
    let root_s = root.to_string_lossy().to_string();
    let root = match root_s.strip_prefix(r"\\?\") {
        Some(stripped) => Path::new(stripped).to_path_buf(),
        None => root,
    };
    println!("cargo:rerun-if-changed=../studios");

    let mut files = Vec::new();
    if root.is_dir() {
        walk(&root, &mut files);
    }
    files.sort();

    let mut out = String::from("pub static STUDIOS_FILES: &[(&str, &[u8])] = &[\n");
    for abs in &files {
        let rel = abs.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let fwd = abs.to_string_lossy().replace('\\', "/");
        // Raw string: windows paths never contain the "# terminator sequence.
        let _ = write!(out, "    ({rel:?}, include_bytes!(r#\"{fwd}\"#)),\n");
    }
    out.push_str("];\n");

    let out_dir = std::env::var("OUT_DIR").unwrap();
    std::fs::write(Path::new(&out_dir).join("studios_payload.rs"), out).unwrap();
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            walk(&path, out);
        } else {
            out.push(path);
        }
    }
}
