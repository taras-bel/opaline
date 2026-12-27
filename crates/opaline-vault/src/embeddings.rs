//! Semantic embeddings for the vault: fastembed (ONNX, fully local —
//! no network, no API key, no cost per call) with the multilingual-e5-small
//! model because the vault speaks Russian as much as English.
//!
//! The resilience contract is the load-bearing decision. Embeddings are a
//! cache accelerator, never a requirement, and the state machine exists
//! because of one concrete failure shape: the first-ever run downloads
//! ~120MB, and a search that BLOCKED on that download would turn a cache
//! warmup into a user-facing stall. So: searches embed only when the
//! model is already warm (`Ready`); anything else skips the semantic half
//! and FTS carries the search alone until the background warmup finishes.
//! A machine without the model (offline, HF unreachable) degrades to
//! FTS-only forever and every feature keeps working.
//!
//! e5 prefix discipline is not optional: the model family is trained with
//! "query: "/"passage: " prefixes and degrades measurably without them.
//! Vectors are unit-normalized at embedding time, so cosine similarity is
//! a plain dot product in the scan — and at vault scale (hundreds of
//! notes) brute-force scan is microseconds; sqlite-vec's indexing would
//! pay for itself only at evidence scale (100k+), which the vault is not.

use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};
use std::sync::{Mutex, RwLock};

enum ModelState {
    /// Never attempted — warmup has not run yet.
    Cold,
    /// Warmup is loading or downloading right now — searches skip.
    Loading,
    Ready(Mutex<TextEmbedding>),
    /// Environmental failure (offline first run). Stays failed for the
    /// process lifetime: retrying per search would multiply the stall,
    /// not the availability.
    Failed,
}

static STATE: RwLock<ModelState> = RwLock::new(ModelState::Cold);

/// Load the model synchronously — the warmup path, meant for a
/// background thread in the app wiring. Idempotent; concurrent callers
/// collapse onto the same attempt through the Loading state.
pub fn warm() {
    {
        let state = STATE.read().unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*state {
            ModelState::Ready(_) | ModelState::Failed | ModelState::Loading => return,
            ModelState::Cold => {}
        }
    }
    {
        let mut state = STATE.write().unwrap_or_else(|poisoned| poisoned.into_inner());
        match &*state {
            ModelState::Ready(_) | ModelState::Failed | ModelState::Loading => return,
            ModelState::Cold => {
                *state = ModelState::Loading;
            }
        }
    }
    let mut options = TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
        .with_show_download_progress(false);
    // opaline manages its own large artifacts in one place — same
    // discipline as the cqs/browser binaries.
    if let Some(dir) = crate::opaline_data_dir().map(|d| d.join("fastembed")) {
        options = options.with_cache_dir(dir);
    }
    let outcome = TextEmbedding::try_new(options);
    let mut state = STATE.write().unwrap_or_else(|poisoned| poisoned.into_inner());
    match outcome {
        Ok(model) => *state = ModelState::Ready(Mutex::new(model)),
        Err(_) => *state = ModelState::Failed,
    }
}

/// Embed only when the model is already warm — the search-path contract.
fn with_ready<T>(f: impl FnOnce(&mut TextEmbedding) -> Option<T>) -> Option<T> {
    let state = STATE.read().unwrap_or_else(|poisoned| poisoned.into_inner());
    match &*state {
        ModelState::Ready(m) => {
            let mut guard = m.lock().ok()?;
            f(&mut guard)
        }
        _ => None,
    }
}

/// Is the semantic half available right now?
pub fn is_ready() -> bool {
    matches!(&*STATE.read().unwrap_or_else(|poisoned| poisoned.into_inner()), ModelState::Ready(_))
}

/// Embed document texts (passage-prefixed per e5 discipline). None when
/// the model is not warm — callers treat that as "semantic half absent",
/// never as a hard error. Vectors come back unit-normalized.
pub fn embed_passages(texts: &[String]) -> Option<Vec<Vec<f32>>> {
    let prefixed: Vec<String> = texts.iter().map(|t| format!("passage: {t}")).collect();
    with_ready(|model| {
        let mut vectors = model.embed(prefixed, None).ok()?;
        for v in &mut vectors {
            normalize(v);
        }
        Some(vectors)
    })
}

/// Embed a search query (query-prefixed). Same None contract.
pub fn embed_query(text: &str) -> Option<Vec<f32>> {
    with_ready(|model| {
        let mut vectors = model.embed(vec![format!("query: {text}")], None).ok()?;
        let mut v = vectors.pop()?;
        normalize(&mut v);
        Some(v)
    })
}

fn normalize(v: &mut [f32]) {
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-9 {
        for x in v.iter_mut() {
            *x /= norm;
        }
    }
}

/// Cosine similarity of unit-normalized vectors is a dot product.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Stable content hash for staleness detection — FNV-1a, stable across
/// processes and versions (unlike DefaultHasher), zero dependencies at
/// note-hash sizes.
pub fn content_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in text.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Serialize f32s little-endian for the blob column.
pub fn vector_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn blob_to_vector(blob: &[u8]) -> Vec<f32> {
    blob.chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect()
}
