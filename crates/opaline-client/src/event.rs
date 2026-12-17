//! Server-Sent Events from `/api/event`.
//!
//! The stream is volatile by contract: a slow consumer overflows and the
//! server fails the stream, and events during a disconnect are missed. The
//! GUI therefore refetches the open session after a reconnect instead of
//! assuming the stream is complete.

use anyhow::Result;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};

/// One decoded event: `type` plus the raw `data` payload.
#[derive(Debug, Clone)]
pub struct Event {
    pub kind: String,
    pub data: Value,
}

impl Event {
    /// Session this event belongs to, if any. The payloads nest it
    /// differently per event type (`data.sessionID`, `data.info.id`, ...), so
    /// the first string value under a `sessionID` key anywhere in the payload
    /// is used.
    pub fn session_id(&self) -> Option<String> {
        find_key(&self.data, "sessionID")
    }

    /// One-line summary for logs and the status bar.
    pub fn summary(&self) -> String {
        match self.session_id() {
            Some(id) => format!("{} ({id})", self.kind),
            None => self.kind.clone(),
        }
    }
}

fn find_key(v: &Value, key: &str) -> Option<String> {
    match v {
        Value::Object(map) => {
            if let Some(Value::String(s)) = map.get(key) {
                return Some(s.clone());
            }
            map.values().find_map(|x| find_key(x, key))
        }
        Value::Array(arr) => arr.iter().find_map(|x| find_key(x, key)),
        _ => None,
    }
}

/// Blocking SSE reader over an HTTP response body.
pub struct EventStream {
    reader: BufReader<Box<dyn Read + Send>>,
    data: String,
}

impl EventStream {
    pub fn new(reader: Box<dyn Read + Send>) -> Self {
        Self {
            reader: BufReader::new(reader),
            data: String::new(),
        }
    }

    /// Next event; `None` at end of stream.
    pub fn next_event(&mut self) -> Option<Result<Event>> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {}
                Err(e) => return Some(Err(e.into())),
            }
            let line = line.trim_end_matches(['\r', '\n']);
            if line.is_empty() {
                if self.data.is_empty() {
                    continue;
                }
                let payload = std::mem::take(&mut self.data);
                return Some(parse_event(&payload));
            }
            if let Some(rest) = line.strip_prefix("data:") {
                if !self.data.is_empty() {
                    self.data.push('\n');
                }
                self.data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
            }
            // `event:`, `id:`, `retry:` and comment lines carry nothing the
            // GUI needs: the JSON payload repeats the event type.
        }
    }
}

fn parse_event(payload: &str) -> Result<Event> {
    let v: Value = serde_json::from_str(payload)?;
    let kind = v
        .get("type")
        .and_then(|t| t.as_str())
        .unwrap_or("unknown")
        .to_string();
    let data = v.get("data").cloned().unwrap_or(Value::Null);
    Ok(Event { kind, data })
}

/// Iterate events until the stream ends or errors.
impl Iterator for EventStream {
    type Item = Result<Event>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_event()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_of(text: &'static str) -> EventStream {
        EventStream::new(Box::new(std::io::Cursor::new(text.as_bytes().to_vec())))
    }

    #[test]
    fn parses_sse_frames_and_ignores_other_fields() {
        let mut s = stream_of(
            ": comment\n\
             event: message.updated\n\
             id: 7\n\
             data: {\"type\":\"message.updated\",\"data\":{\"sessionID\":\"ses_1\"}}\n\
             \n\
             data: {\"type\":\"server.connected\",\"data\":{}}\n\
             \n",
        );
        let a = s.next().unwrap().unwrap();
        assert_eq!(a.kind, "message.updated");
        assert_eq!(a.session_id().as_deref(), Some("ses_1"));
        let b = s.next().unwrap().unwrap();
        assert_eq!(b.kind, "server.connected");
        assert!(b.session_id().is_none());
        assert!(s.next().is_none());
    }

    #[test]
    fn nested_session_ids_are_found() {
        let e = parse_event(
            r#"{"type":"session.idle","data":{"info":{"id":"x","sessionID":"ses_2"},"n":1}}"#,
        )
        .unwrap();
        assert_eq!(e.session_id().as_deref(), Some("ses_2"));
        assert_eq!(e.summary(), "session.idle (ses_2)");
    }

    #[test]
    fn invalid_json_is_an_error_not_a_panic() {
        let mut s = stream_of("data: {not json}\n\n");
        let r = s.next().unwrap();
        assert!(r.is_err());
    }

    #[test]
    fn multiline_data_is_joined() {
        let mut s = stream_of("data: {\"type\":\"a\",\ndata: \"data\":{}}\n\n");
        let e = s.next().unwrap().unwrap();
        assert_eq!(e.kind, "a");
    }
}
