//! Needs-attention aggregation from server events.
//!
//! The agent asks for something (a permission, a form) or finishes; the event
//! stream says which session it was. This module keeps one bounded, deduped
//! list of those items so the shell can show a global "needs you" center and
//! raise a notification, independent of which session is open.

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AttentionKind {
    Permission,
    Form,
}

impl AttentionKind {
    pub fn label(self) -> &'static str {
        match self {
            AttentionKind::Permission => "permission",
            AttentionKind::Form => "question",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttentionItem {
    pub session: String,
    pub kind: AttentionKind,
    pub summary: String,
    /// Epoch millis of the event.
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AttentionChange {
    Add(AttentionItem),
    /// The request was answered/cancelled (all items of that kind).
    Remove { session: String, kind: AttentionKind },
}

/// Maximum retained items; older ones are dropped first.
pub const ATTENTION_MAX: usize = 20;

fn session_of(data: &Value) -> Option<String> {
    fn find(v: &Value) -> Option<String> {
        match v {
            Value::Object(map) => {
                if let Some(Value::String(s)) = map.get("sessionID") {
                    return Some(s.clone());
                }
                map.values().find_map(find)
            }
            Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    find(data)
}

/// Map one event to an attention change (or nothing).
pub fn change_from_event(kind: &str, data: &Value, now: i64) -> Option<AttentionChange> {
    match kind {
        "permission.asked" => {
            let session = session_of(data)?;
            let action = data.get("action").and_then(|a| a.as_str()).unwrap_or("action");
            let res = data
                .get("resources")
                .and_then(|r| r.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .take(2)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let summary = if res.is_empty() {
                action.to_string()
            } else {
                format!("{action}: {res}")
            };
            Some(AttentionChange::Add(AttentionItem {
                session,
                kind: AttentionKind::Permission,
                summary,
                at: now,
            }))
        }
        "permission.replied" => Some(AttentionChange::Remove {
            session: session_of(data)?,
            kind: AttentionKind::Permission,
        }),
        "form.created" => {
            let form = data.get("form")?;
            let session = form.get("sessionID").and_then(|s| s.as_str())?.to_string();
            let title = form
                .get("title")
                .and_then(|t| t.as_str())
                .unwrap_or("question")
                .to_string();
            Some(AttentionChange::Add(AttentionItem {
                session,
                kind: AttentionKind::Form,
                summary: title,
                at: now,
            }))
        }
        "form.replied" | "form.cancelled" => Some(AttentionChange::Remove {
            session: session_of(data)?,
            kind: AttentionKind::Form,
        }),
        _ => None,
    }
}

/// Insert or replace by (session, kind); trims to `ATTENTION_MAX` oldest.
pub fn upsert(items: &mut Vec<AttentionItem>, item: AttentionItem) {
    if let Some(slot) = items
        .iter_mut()
        .find(|i| i.session == item.session && i.kind == item.kind)
    {
        *slot = item;
        return;
    }
    items.push(item);
    if items.len() > ATTENTION_MAX {
        items.sort_by_key(|i| i.at);
        let drop = items.len() - ATTENTION_MAX;
        items.drain(..drop);
    }
}

/// Remove every item of a session/kind pair.
pub fn remove(items: &mut Vec<AttentionItem>, session: &str, kind: AttentionKind) {
    items.retain(|i| !(i.session == session && i.kind == kind));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn permission_asked_becomes_an_item() {
        let data = json!({"id": "per_1", "sessionID": "ses_1", "action": "bash",
                          "resources": ["git status", "cargo test", "third"]});
        match change_from_event("permission.asked", &data, 100).unwrap() {
            AttentionChange::Add(i) => {
                assert_eq!(i.session, "ses_1");
                assert_eq!(i.kind, AttentionKind::Permission);
                assert_eq!(i.summary, "bash: git status, cargo test");
                assert_eq!(i.at, 100);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn form_created_reads_nested_form() {
        let data = json!({"form": {"id": "f1", "sessionID": "ses_2", "title": "Pick a name", "fields": []}});
        match change_from_event("form.created", &data, 5).unwrap() {
            AttentionChange::Add(i) => {
                assert_eq!(i.session, "ses_2");
                assert_eq!(i.kind, AttentionKind::Form);
                assert_eq!(i.summary, "Pick a name");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn replies_remove_items() {
        let d = json!({"sessionID": "ses_1", "requestID": "per_1", "reply": "once"});
        assert_eq!(
            change_from_event("permission.replied", &d, 0),
            Some(AttentionChange::Remove { session: "ses_1".into(), kind: AttentionKind::Permission })
        );
        let d = json!({"id": "f1", "sessionID": "ses_2", "answer": {}});
        assert_eq!(
            change_from_event("form.replied", &d, 0),
            Some(AttentionChange::Remove { session: "ses_2".into(), kind: AttentionKind::Form })
        );
        assert_eq!(
            change_from_event("form.cancelled", &d, 0),
            Some(AttentionChange::Remove { session: "ses_2".into(), kind: AttentionKind::Form })
        );
    }

    #[test]
    fn unrelated_or_incomplete_events_are_ignored() {
        assert!(change_from_event("message.updated", &json!({"sessionID": "x"}), 0).is_none());
        assert!(change_from_event("permission.asked", &json!({"action": "bash"}), 0).is_none());
        assert!(change_from_event("form.created", &json!({}), 0).is_none());
    }

    #[test]
    fn upsert_dedupes_by_session_and_kind() {
        let mut items = Vec::new();
        upsert(&mut items, AttentionItem { session: "a".into(), kind: AttentionKind::Permission, summary: "one".into(), at: 1 });
        upsert(&mut items, AttentionItem { session: "a".into(), kind: AttentionKind::Form, summary: "q".into(), at: 2 });
        upsert(&mut items, AttentionItem { session: "a".into(), kind: AttentionKind::Permission, summary: "updated".into(), at: 3 });
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|i| i.summary == "updated"));
        assert!(!items.iter().any(|i| i.summary == "one"));
    }

    #[test]
    fn upsert_caps_to_the_newest() {
        let mut items = Vec::new();
        for n in 0..(ATTENTION_MAX + 5) {
            upsert(&mut items, AttentionItem { session: format!("s{n}"), kind: AttentionKind::Form, summary: n.to_string(), at: n as i64 });
        }
        assert_eq!(items.len(), ATTENTION_MAX);
        assert!(items.iter().all(|i| i.at >= 5));
    }

    #[test]
    fn remove_matches_session_and_kind_only() {
        let mut items = vec![
            AttentionItem { session: "a".into(), kind: AttentionKind::Permission, summary: String::new(), at: 0 },
            AttentionItem { session: "a".into(), kind: AttentionKind::Form, summary: String::new(), at: 0 },
            AttentionItem { session: "b".into(), kind: AttentionKind::Permission, summary: String::new(), at: 0 },
        ];
        remove(&mut items, "a", AttentionKind::Permission);
        assert_eq!(items.len(), 2);
        assert!(items.iter().all(|i| !(i.session == "a" && i.kind == AttentionKind::Permission)));
    }
}
