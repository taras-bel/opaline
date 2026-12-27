//! The make-or-break spike for SWE models in opaline: does the Cognition
//! cloud accept a `cog_` PAT as the metadata api_key, mint a user JWT, and
//! stream a real swe-1-6 completion over Connect-RPC + hand-rolled protobuf?
//!
//! Wire format reverse-engineered by the opencode-windsurf-auth project
//! (public reference implementation); this is a minimal Rust transcription
//! of the documented shapes, not new reverse engineering.
//!
//!   DEVIN_MCP_KEY=cog_... cargo run -p opaline-providers --example windsurf_spike

use anyhow::{anyhow, bail, Context};
use std::io::Write as _;

// ---------------------------------------------------------------------------
// Minimal protobuf wire encode/decode — proto3, only what the shapes need.
// ---------------------------------------------------------------------------

fn encode_varint(mut v: u64) -> Vec<u8> {
    let mut out = Vec::new();
    while v > 127 {
        out.push((v as u8 & 0x7f) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
    out
}

fn encode_tag(field: u32, wire: u32) -> Vec<u8> {
    encode_varint(((field << 3) | wire) as u64)
}

fn encode_string(field: u32, s: &str) -> Vec<u8> {
    let mut out = encode_tag(field, 2);
    out.extend(encode_varint(s.len() as u64));
    out.extend(s.as_bytes());
    out
}

fn encode_message(field: u32, body: &[u8]) -> Vec<u8> {
    let mut out = encode_tag(field, 2);
    out.extend(encode_varint(body.len() as u64));
    out.extend(body);
    out
}

fn encode_varint_field(field: u32, v: u64) -> Vec<u8> {
    let mut out = encode_tag(field, 0);
    out.extend(encode_varint(v));
    out
}

fn encode_double_field(field: u32, v: f64) -> Vec<u8> {
    let mut out = encode_tag(field, 1);
    out.extend(v.to_le_bytes());
    out
}

fn decode_varint(buf: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    let mut res = 0u64;
    let mut shift = 0;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        res |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(res);
        }
        shift += 7;
    }
    Err(anyhow!("truncated varint"))
}

struct Field {
    num: u32,
    wire: u32,
    value: FieldValue,
}

enum FieldValue {
    Varint(u64),
    Bytes(Vec<u8>),
}

fn iter_fields(buf: &[u8]) -> Vec<Field> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < buf.len() {
        let Ok(tag) = decode_varint(buf, &mut pos) else { break };
        let num = (tag >> 3) as u32;
        let wire = (tag & 7) as u32;
        match wire {
            0 => match decode_varint(buf, &mut pos) {
                Ok(v) => out.push(Field { num, wire, value: FieldValue::Varint(v) }),
                Err(_) => break,
            },
            1 => {
                if pos + 8 > buf.len() {
                    break;
                }
                out.push(Field { num, wire, value: FieldValue::Bytes(buf[pos..pos + 8].to_vec()) });
                pos += 8;
            }
            5 => {
                if pos + 4 > buf.len() {
                    break;
                }
                out.push(Field { num, wire, value: FieldValue::Bytes(buf[pos..pos + 4].to_vec()) });
                pos += 4;
            }
            2 => match decode_varint(buf, &mut pos) {
                Ok(len) => {
                    let len = len as usize;
                    if pos + len > buf.len() {
                        break;
                    }
                    out.push(Field { num, wire, value: FieldValue::Bytes(buf[pos..pos + len].to_vec()) });
                    pos += len;
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    out
}

fn as_str(f: &FieldValue) -> Option<String> {
    match f {
        FieldValue::Bytes(b) => String::from_utf8(b.clone()).ok(),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Connect-RPC framing: [flags:1][len:4 BE][payload] — 0x01 gzip, 0x02 trailer.
// ---------------------------------------------------------------------------

fn frame_connect(body: &[u8]) -> Vec<u8> {
    // Uncompressed request frame — compression is optional.
    let mut out = vec![0u8];
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
    out
}

fn parse_connect_frames(buf: &[u8]) -> anyhow::Result<Vec<(u8, Vec<u8>)>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + 5 <= buf.len() {
        let flags = buf[pos];
        let len = u32::from_be_bytes([buf[pos + 1], buf[pos + 2], buf[pos + 3], buf[pos + 4]]) as usize;
        if pos + 5 + len > buf.len() {
            bail!("truncated connect frame at {pos}");
        }
        let mut payload = buf[pos + 5..pos + 5 + len].to_vec();
        if flags & 0x01 != 0 {
            use std::io::Read;
            let mut dec = flate2::read::GzDecoder::new(&payload[..]);
            let mut raw = Vec::new();
            dec.read_to_end(&mut raw).context("gunzip connect frame")?;
            payload = raw;
        }
        out.push((flags, payload));
        pos += 5 + len;
        if flags & 0x02 != 0 {
            break; // end-of-stream trailer
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Request shapes — field numbers from the documented mitm capture.
// ---------------------------------------------------------------------------

fn timestamp_now() -> Vec<u8> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    encode_varint_field(1, secs)
}

fn build_metadata(api_key: &str, user_jwt: Option<&str>, session_id: &str, request_id: u64, trigger_id: &str) -> Vec<u8> {
    let version = "2.0.0"; // cloud rejects unknown version strings — pinned known-good
    let mut parts = vec![
        encode_string(1, "windsurf"),
        encode_string(2, version),
        encode_string(3, api_key),
        encode_string(4, "en"),
        encode_string(5, "windows"),
        encode_string(7, version),
        encode_varint_field(9, request_id),
        encode_string(10, session_id),
        encode_string(12, "windsurf"),
        encode_message(16, &timestamp_now()),
        encode_string(25, trigger_id),
        encode_string(26, "Unset"),
        encode_string(28, "windsurf"),
    ];
    if let Some(jwt) = user_jwt {
        parts.push(encode_string(21, jwt));
    }
    parts.concat()
}

fn build_chat_request(api_key: &str, user_jwt: &str, model_uid: &str, user_text: &str, cascade_id: &str, session_id: &str) -> Vec<u8> {
    let metadata = build_metadata(api_key, Some(user_jwt), session_id, 1, &uuid_simple());
    let meta_field = encode_message(1, &metadata);

    // One user ChatMessagePrompt: source=1 (user), prompt text, rough token
    // estimate, telemetry-ok.
    let prompt_msg = [
        encode_varint_field(2, 1),
        encode_string(3, user_text),
        encode_varint_field(4, (user_text.len() / 4).max(1) as u64),
        encode_varint_field(5, 1),
    ]
    .concat();
    let prompt_field = encode_message(3, &prompt_msg);

    // CompletionConfiguration — LS-shipped defaults.
    let completion = [
        encode_varint_field(1, 1),
        encode_varint_field(2, 64000),
        encode_varint_field(3, 128000),
        encode_double_field(5, 0.7),
        encode_double_field(6, 0.95),
        encode_varint_field(7, 50),
        encode_double_field(8, 1.0),
        encode_double_field(11, 1.0),
    ]
    .concat();
    let completion_field = encode_message(8, &completion);

    [
        meta_field,
        prompt_field,
        encode_varint_field(7, 5), // request_type CASCADE
        completion_field,
        encode_string(16, cascade_id),
        encode_string(21, model_uid),
        encode_string(22, &uuid_simple()), // prompt_id
    ]
    .concat()
}

fn uuid_simple() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", t.as_secs() as u32, (t.subsec_nanos() & 0xffff) as u16, 0x4000u16, 0x8000u16, (t.as_nanos() & 0xffffffffffff) as u64)
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let api_key = std::env::var("DEVIN_MCP_KEY").context("DEVIN_MCP_KEY env (the cog_ PAT)")?;
    let host = "https://server.codeium.com";
    let client = reqwest::Client::new();

    // ---- Step 1: mint the user JWT — the auth make-or-break ---------------
    println!("== step 1: GetUserJwt with cog_ key as api_key");
    let session_id = uuid_simple();
    let meta = build_metadata(&api_key, None, &session_id, 1, &uuid_simple());
    let body = encode_message(1, &meta);
    let resp = client
        .post(format!("{host}/exa.auth_pb.AuthService/GetUserJwt"))
        .header("content-type", "application/proto")
        .header("connect-protocol-version", "1")
        .body(body)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    let status = resp.status();
    let bytes = resp.bytes().await?;
    if !status.is_success() {
        bail!("GetUserJwt HTTP {status}: {}", String::from_utf8_lossy(&bytes).chars().take(400).collect::<String>());
    }
    let mut jwt = None;
    for f in iter_fields(&bytes) {
        if f.num == 1 && f.wire == 2 {
            if let Some(s) = as_str(&f.value) {
                if s.starts_with("eyJ") {
                    jwt = Some(s);
                    break;
                }
            }
        }
    }
    let Some(jwt) = jwt else {
        bail!("no jwt in GetUserJwt response — fields: {:?}", iter_fields(&bytes).iter().map(|f| f.num).collect::<Vec<_>>());
    };
    println!("   jwt minted ({} chars) — the cog_ key IS accepted as api_key", jwt.len());

    // ---- Step 1.5: the per-account model catalog — server truth about
    // which model uids exist and which this tier actually entitles --------
    println!("== step 1.5: GetCascadeModelConfigs");
    let meta2 = build_metadata(&api_key, None, &session_id, 2, &uuid_simple());
    let body2 = encode_message(1, &meta2);
    let resp2 = client
        .post(format!("{host}/exa.api_server_pb.ApiServerService/GetCascadeModelConfigs"))
        .header("content-type", "application/proto")
        .header("connect-protocol-version", "1")
        .body(body2)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await?;
    let bytes2 = resp2.bytes().await?;
    let mut models: Vec<(String, String, bool)> = Vec::new();
    for f in iter_fields(&bytes2) {
        if f.num != 1 || f.wire != 2 {
            continue;
        }
        let bytes = match &f.value {
            FieldValue::Bytes(b) => b.clone(),
            _ => continue,
        };
        let mut label = String::new();
        let mut uid = String::new();
        let mut disabled = false;
        for sf in iter_fields(&bytes) {
            match (sf.num, sf.wire) {
                (1, 2) => {
                    if let Some(v) = as_str(&sf.value) {
                        label = v;
                    }
                }
                (4, 0) => {
                    if let FieldValue::Varint(v) = sf.value {
                        disabled = v == 1;
                    }
                }
                (22, 2) => {
                    if let Some(v) = as_str(&sf.value) {
                        uid = v;
                    }
                }
                _ => {}
            }
        }
        if !uid.is_empty() {
            models.push((uid, label, disabled));
        }
    }
    println!("   catalog: {} models", models.len());
    for (uid, label, disabled) in &models {
        let avail = if *disabled { "DISABLED" } else { "enabled" };
        println!("   [{avail}] {uid} — {label}");
    }
    // Pick the chat target: first enabled uid that mentions swe, preferring
    // the newest generation. The catalog is server truth; guessing uids is
    // how we ended up probing a retired model.
    let pick = models
        .iter()
        .filter(|(uid, _, disabled)| !disabled && uid.contains("swe"))
        .max_by_key(|(uid, _, _)| uid.clone())
        .map(|(uid, _, _)| uid.clone());
    let Some(model_uid) = pick else {
        bail!("no enabled swe model in the catalog — nothing to spike against");
    };
    println!("   spiking against catalog-picked uid: {model_uid}");

    // ---- Step 2: stream a real completion -----------------------------------
    println!("== step 2: GetChatMessage streaming {model_uid}");
    let cascade_id = uuid_simple();
    let proto = build_chat_request(
        &api_key,
        &jwt,
        &model_uid,
        "Reply with exactly the word: spike-ok",
        &cascade_id,
        &session_id,
    );
    let body = frame_connect(&proto);
    let resp = client
        .post(format!("{host}/exa.api_server_pb.ApiServerService/GetChatMessage"))
        .header("content-type", "application/connect+proto")
        .header("connect-protocol-version", "1")
        .body(body)
        .timeout(std::time::Duration::from_secs(120))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        bail!("GetChatMessage HTTP {status}: {}", text.chars().take(400).collect::<String>());
    }
    let bytes = resp.bytes().await?;
    println!("   response: {} bytes", bytes.len());

    let mut visible = String::new();
    let mut reasoning = String::new();
    let mut finish = None;
    for (flags, payload) in parse_connect_frames(&bytes)? {
        if flags & 0x02 != 0 {
            let trailer = String::from_utf8_lossy(&payload);
            if trailer.trim().len() > 2 {
                println!("   trailer: {}", trailer.chars().take(300).collect::<String>());
            }
            continue;
        }
        for f in iter_fields(&payload) {
            match (f.num, f.wire) {
                (3, 2) => {
                    if let Some(s) = as_str(&f.value) {
                        visible.push_str(&s);
                    }
                }
                (9, 2) => {
                    if let Some(s) = as_str(&f.value) {
                        reasoning.push_str(&s);
                    }
                }
                (5, 0) => {
                    if let FieldValue::Varint(v) = f.value {
                        finish = Some(v);
                    }
                }
                _ => {}
            }
        }
    }
    println!("   visible text: {visible:?}");
    if !reasoning.is_empty() {
        println!("   reasoning: {:?}", reasoning.chars().take(150).collect::<String>());
    }
    println!("   finish reason: {finish:?} (2=stop_pattern normal, 10=tool_calls)");
    if visible.trim().is_empty() {
        bail!("empty completion — something in the wire is off");
    }
    println!();
    println!("SPIKE PASSED: cog_ auth + swe-1-6 streaming completion both work");
    std::io::stdout().flush().ok();
    Ok(())
}
