//! Shared Retry-After parsing (O4-07): one implementation of the HTTP
//! rule every provider boundary uses instead of five divergent ones.
//!
//! The header comes in two legal shapes — integer seconds or an
//! HTTP-date — and servers send both in the wild. The cap exists because
//! the header is server-controlled: a hostile or buggy endpoint asking
//! for an hour of sleep must not get it. Absent or unparseable means
//! the caller falls back to its own backoff, which is why this returns
//! Option rather than a default.

use std::time::Duration;

/// The most we will ever wait because a server asked. 60s is long enough
/// for real rate-limit windows to reset and short enough that a stuck
/// retry budget still fails in human time.
pub const RETRY_AFTER_CAP: Duration = Duration::from_secs(60);

/// Parse a Retry-After header value into a wait duration, capped at
/// [`RETRY_AFTER_CAP`]. Returns None when the value is missing, empty,
/// or neither legal shape — never a guess.
pub fn parse_retry_after(value: Option<&str>) -> Option<Duration> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    // Shape one: integer seconds (the common case).
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs).min(RETRY_AFTER_CAP));
    }
    // Shape two: HTTP-date — "Wed, 21 Oct 2015 07:28:00 GMT" and the two
    // obsolete-but-legal variants. We parse the common IMF-fixdate shape
    // manually: day-name, DD Mon YYYY HH:MM:SS GMT. Anything else is not
    // worth a chrono dependency for a header this simple.
    parse_http_date(raw).map(|d| d.min(RETRY_AFTER_CAP))
}

/// Seconds from now until an IMF-fixdate. Negative (past dates) clamps to
/// zero — a date in the past means "already due", not an error.
fn parse_http_date(raw: &str) -> Option<Duration> {
    // Strip the weekday prefix: "<day>, " — required by the shape.
    let comma = raw.find(", ")?;
    let rest = raw[comma + 2..].trim();
    // "21 Oct 2015 07:28:00 GMT"
    let parts: Vec<&str> = rest.split(' ').collect();
    // "21 Oct 2015 07:28:00 GMT" splits into five parts — the GMT literal
    // is its own token, and the RFC shape requires it.
    if parts.len() != 5 || parts[4] != "GMT" {
        return None;
    }
    let day: u64 = parts[0].parse().ok()?;
    let month = match parts[1] {
        "Jan" => 1u64, "Feb" => 2, "Mar" => 3, "Apr" => 4, "May" => 5, "Jun" => 6,
        "Jul" => 7, "Aug" => 8, "Sep" => 9, "Oct" => 10, "Nov" => 11, "Dec" => 12,
        _ => return None,
    };
    let year: u64 = parts[2].parse().ok()?;
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: u64 = hms[0].parse().ok()?;
    let min: u64 = hms[1].parse().ok()?;
    let sec: u64 = hms[2].parse().ok()?;
    let target = days_from_civil(year, month, day) * 86_400 + hour * 3600 + min * 60 + sec;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(Duration::from_secs(target.saturating_sub(now)))
}

/// Days since unix epoch for a civil date — the standard proleptic
/// conversion, correct for the post-1970 range HTTP-dates live in.
fn days_from_civil(y: u64, m: u64, d: u64) -> u64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    (era * 146_097 + doe).saturating_sub(719_468)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_seconds_parse_and_cap() {
        assert_eq!(parse_retry_after(Some("30")), Some(Duration::from_secs(30)));
        assert_eq!(parse_retry_after(Some("0")), Some(Duration::from_secs(0)));
        // server-controlled values are capped — never an hour of sleep
        assert_eq!(parse_retry_after(Some("3600")), Some(RETRY_AFTER_CAP));
    }

    #[test]
    fn absent_and_garbage_fall_back() {
        assert_eq!(parse_retry_after(None), None);
        assert_eq!(parse_retry_after(Some("")), None);
        assert_eq!(parse_retry_after(Some("soon")), None);
        assert_eq!(parse_retry_after(Some("-5")), None);
    }

    #[test]
    fn http_date_in_past_is_zero_wait() {
        assert_eq!(
            parse_retry_after(Some("Wed, 21 Oct 2015 07:28:00 GMT")),
            Some(Duration::from_secs(0)),
            "a date in the past means already due"
        );
    }

    #[test]
    fn days_from_civil_sanity() {
        // 1970-01-01 is day zero; 1970-01-02 day one. 2000-01-01 = 10957.
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(1970, 1, 2), 1);
        assert_eq!(days_from_civil(2000, 1, 1), 10957);
        assert_eq!(days_from_civil(2015, 10, 21), 16729); // 1445385600/86400 exact
    }
}

/// Structured establishment failure: the HTTP status, the server-asked
/// wait where one was sent, and the truncated body for diagnostics.
/// Carried through anyhow so consumers downcast instead of parsing
/// message strings — the seam the older message-grep classification
/// documented as temporary. Display deliberately matches the historical
/// "…failed with {status}: {body}" shape so any residual string matching
/// (overflow detection scans for other phrases entirely) keeps working.
#[derive(Debug)]
pub struct HttpStatusError {
    pub status: u16,
    pub retry_after: Option<std::time::Duration>,
    pub body: String,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "completion failed with {}: {}", self.status, self.body)
    }
}

impl std::error::Error for HttpStatusError {}

/// Build the structured error from a failed response's parts. Header
/// extraction is case-insensitive per HTTP; absence degrades to None and
/// the caller's own backoff — never a guess.
pub fn http_status_error(status: u16, headers: &reqwest::header::HeaderMap, body: String) -> anyhow::Error {
    let retry_after = headers
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(Some(v)));
    HttpStatusError { status, retry_after, body }.into()
}

/// Downcast helper for consumers: the status and server-asked wait of an
/// establishment failure, wherever the error sits in the anyhow chain.
pub fn status_details(err: &anyhow::Error) -> Option<(u16, Option<std::time::Duration>)> {
    err.chain().find_map(|e| e.downcast_ref::<HttpStatusError>()).map(|e| (e.status, e.retry_after))
}
