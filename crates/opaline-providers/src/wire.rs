//! Protobuf + Connect-RPC wire primitives for the Cognition/Windsurf cloud.
//!
//! The protocol is reverse-engineered public knowledge (the
//! opencode-windsurf-auth project documents it against mitm captures of the
//! official language server): unary RPCs are raw protobuf POSTs with
//! `application/proto`, streaming RPCs are Connect-RPC framed —
//! `[flags:1][len:4 BE][payload]` where flag 0x01 means gzip and 0x02 marks
//! the end-of-stream trailer. This module is deliberately dependency-light:
//! hand-rolled proto3 varint/length-delimited codecs cover every shape the
//! chat protocol needs, and the only compression direction we must support
//! is decompress (requests may be sent uncompressed).
//!
//! Why hand-rolled rather than prost: the .proto sources are not public —
//! the field numbers ARE the schema, so generated code would add a build
//! step without adding any truth.

use anyhow::{anyhow, bail, Context};

// ---------------------------------------------------------------------------
// Encode
// ---------------------------------------------------------------------------

pub fn encode_varint(mut v: u64) -> Vec<u8> {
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

/// Length-delimited string field (wire type 2).
pub fn encode_string(field: u32, s: &str) -> Vec<u8> {
    let mut out = encode_tag(field, 2);
    out.extend(encode_varint(s.len() as u64));
    out.extend(s.as_bytes());
    out
}

/// Length-delimited embedded message (wire type 2).
pub fn encode_message(field: u32, body: &[u8]) -> Vec<u8> {
    let mut out = encode_tag(field, 2);
    out.extend(encode_varint(body.len() as u64));
    out.extend(body);
    out
}

/// Varint field (wire type 0) — ints, enums, bools.
pub fn encode_varint_field(field: u32, v: u64) -> Vec<u8> {
    let mut out = encode_tag(field, 0);
    out.extend(encode_varint(v));
    out
}

/// Fixed64 double field (wire type 1) — temperature/top_p floats ride as
/// doubles in the completion configuration.
pub fn encode_double_field(field: u32, v: f64) -> Vec<u8> {
    let mut out = encode_tag(field, 1);
    out.extend(v.to_le_bytes());
    out
}

// ---------------------------------------------------------------------------
// Decode — tolerant iteration: truncation ends the walk, never panics,
// because a mangled frame must degrade to fewer events, not a crashed turn.
// ---------------------------------------------------------------------------

fn decode_varint(buf: &[u8], pos: &mut usize) -> anyhow::Result<u64> {
    let mut res = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        res |= ((b & 0x7f) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok(res);
        }
        shift += 7;
        if shift >= 64 {
            return Err(anyhow!("varint overflow"));
        }
    }
    Err(anyhow!("truncated varint"))
}

#[derive(Debug)]
pub struct Field {
    pub num: u32,
    pub wire: u32,
    pub value: FieldValue,
}

#[derive(Debug)]
pub enum FieldValue {
    Varint(u64),
    Bytes(Vec<u8>),
}

impl FieldValue {
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            FieldValue::Bytes(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_string(&self) -> Option<String> {
        match self {
            FieldValue::Bytes(b) => String::from_utf8(b.clone()).ok(),
            _ => None,
        }
    }

    pub fn as_varint(&self) -> Option<u64> {
        match self {
            FieldValue::Varint(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match self {
            FieldValue::Bytes(b) if b.len() == 4 => Some(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
            _ => None,
        }
    }
}

pub fn iter_fields(buf: &[u8]) -> Vec<Field> {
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
                    // A mangled frame can carry a near-MAX varint length:
                    // pos+len then wraps instead of comparing, the slice
                    // range inverts, and the parser panics inside what is
                    // documented as degrade-never-panic territory.
                    let Some(end) = pos.checked_add(len) else { break };
                    if end > buf.len() {
                        break;
                    }
                    out.push(Field { num, wire, value: FieldValue::Bytes(buf[pos..end].to_vec()) });
                    pos = end;
                }
                Err(_) => break,
            },
            _ => break,
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Connect-RPC streaming frames
// ---------------------------------------------------------------------------

/// Wrap one protobuf body in a single uncompressed Connect frame — the
/// request side of a streaming RPC is exactly one frame.
pub fn frame_connect(body: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8];
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
    out
}

/// Incremental frame parser for a streaming response: TCP chunks split
/// anywhere, so bytes accumulate here and only complete frames come out.
/// The compression flag is handled at extraction (gzip is per-frame).
pub struct ConnectFrameParser {
    buf: Vec<u8>,
}

impl ConnectFrameParser {
    pub fn new() -> Self {
        ConnectFrameParser { buf: Vec::with_capacity(8192) }
    }

    /// Feed one TCP chunk; returns every frame that became complete.
    pub fn feed(&mut self, chunk: &[u8]) -> anyhow::Result<Vec<(u8, Vec<u8>)>> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            if self.buf.len() < 5 {
                break;
            }
            let len = u32::from_be_bytes([self.buf[1], self.buf[2], self.buf[3], self.buf[4]]) as usize;
            if self.buf.len() < 5 + len {
                break;
            }
            let flags = self.buf[0];
            let mut payload = self.buf[5..5 + len].to_vec();
            self.buf.drain(..5 + len);
            if flags & 0x01 != 0 {
                use std::io::Read;
                let mut dec = flate2::read::GzDecoder::new(&payload[..]);
                let mut raw = Vec::new();
                dec.read_to_end(&mut raw).context("gunzip connect frame")?;
                payload = raw;
            }
            out.push((flags, payload));
        }
        Ok(out)
    }

    /// End-of-stream flush: a remainder that isn't a whole frame is a
    /// protocol violation worth surfacing, unlike mid-stream patience.
    pub fn finish(&self) -> anyhow::Result<()> {
        if self.buf.is_empty() {
            Ok(())
        } else {
            bail!("connect stream ended with {} dangling bytes", self.buf.len())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn varint_roundtrip_boundaries() {
        for v in [0u64, 1, 127, 128, 300, u32::MAX as u64, u64::MAX] {
            let enc = encode_varint(v);
            let mut pos = 0;
            assert_eq!(decode_varint(&enc, &mut pos).unwrap(), v);
        }
    }

    #[test]
    fn fields_roundtrip_strings_and_varints() {
        let body = [encode_string(3, "hello"), encode_varint_field(7, 42)].concat();
        let fields = iter_fields(&body);
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].num, 3);
        assert_eq!(fields[0].value.as_string().unwrap(), "hello");
        assert_eq!(fields[1].num, 7);
        assert_eq!(fields[1].value.as_varint().unwrap(), 42);
    }

    #[test]
    fn truncated_input_yields_prefix_not_panic() {
        let body = encode_string(3, "hello");
        let truncated = &body[..body.len() - 2];
        // Must not panic — partial parse is the degradation contract.
        let _ = iter_fields(truncated);
    }

    /// O4-14: a mangled frame carrying a u64::MAX length varint must not
    /// wrap `pos + len` and invert the slice range — the parser degrades
    /// (drops the field) instead of panicking.
    #[test]
    fn max_length_varint_field_degrades_without_panic() {
        // field 3, wire type 2 (length-delimited), length = u64::MAX
        let mut body = encode_varint(((3u32 << 3) | 2) as u64);
        body.extend(encode_varint(u64::MAX));
        // a few real bytes after the length — a wrapping add would try to
        // slice them into the field value; the checked path must not.
        body.extend(b"ab");
        let fields = iter_fields(&body);
        // The field is unparseable garbage: either absent entirely or at
        // minimum no panic and no inverted-range slice. Degrade-never-panic
        // is the contract; the cleanest degradation is dropping the field.
        assert!(fields.is_empty(), "u64::MAX-length field must be dropped, got {fields:?}");
        // A valid leading field followed by the poisoned one still yields
        // the valid prefix.
        let mut mixed = encode_string(1, "good");
        mixed.extend(&body);
        let fields2 = iter_fields(&mixed);
        assert_eq!(fields2.len(), 1);
        assert_eq!(fields2[0].value.as_string().unwrap(), "good");
    }

    #[test]
    fn connect_frames_split_across_chunks() {
        let payload = b"abc";
        let mut frame = vec![0u8];
        frame.extend((payload.len() as u32).to_be_bytes());
        frame.extend(payload);
        // Feed byte-by-byte: every split point must reassemble.
        let mut parser = ConnectFrameParser::new();
        let mut got = Vec::new();
        for byte in &frame {
            got.extend(parser.feed(&[*byte]).unwrap());
        }
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].1, b"abc");
        assert!(parser.finish().is_ok());
    }

    #[test]
    fn dangling_bytes_are_an_error_at_eof() {
        let mut parser = ConnectFrameParser::new();
        parser.feed(&[0u8, 0, 0, 0, 10, 1, 2]).unwrap(); // declares 10, gives 2
        assert!(parser.finish().is_err());
    }
}
