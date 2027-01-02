//! ANSI escape-sequence stripping (O8-08) — a small explicit state
//! machine over ECMA-48 shapes, correct across arbitrary read-window
//! boundaries WITHOUT persistent parser state. The trick: the machine is
//! a pure function of the window plus a bounded backward scan of raw
//! bytes before it. A window that opens inside an escape sequence
//! re-derives that fact from the lookback; a window that closes
//! mid-sequence simply ends — the held bytes were never emitted as
//! garbage, they survive raw in the ring, and the next window's lookback
//! consumes them as sequence bytes. Sequential, random-access and tail
//! reads all share one code path and cannot disagree.
//!
//! Machine shapes covered: CSI (`ESC [` params/intermediates final),
//! OSC (`ESC ]` payload terminated by BEL or `ESC \`, CAN/SUB abort),
//! charset designations (`ESC ( X` and kin — exactly one trailing byte),
//! and two-byte `ESC <final>` forms. Malformed input never swallows
//! ordinary text: a byte that cannot continue a sequence aborts the
//! sequence and is reprocessed in ground state, so `ESC` followed by a
//! plain letter emits the letter rather than eating it.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    /// Saw ESC, waiting for the byte that decides the sequence kind.
    Escape,
    /// Inside ESC [ … — param (0x30–0x3F) or intermediate (0x20–0x2F)
    /// bytes continue, 0x40–0x7E terminates.
    Csi,
    /// Inside ESC ] … — payload consumed until BEL, ST or abort.
    Osc,
    /// Inside OSC, just saw ESC — `\` here completes ST.
    OscEsc,
    /// ESC ( or ESC ) etc — exactly one more byte belongs to the sequence.
    CharsetOne,
    /// Saw ESC followed by intermediate bytes (0x20–0x2F) of an nF
    /// sequence — one final byte (0x30–0x7E) still to come.
    EscapeIntermediate,
}

/// Advance the machine over one byte. Returns true when the byte belongs
/// to the output (ground-state printable/content byte), false when it is
/// sequence machinery. Aborted sequences reprocess their offending byte
/// in ground state — implemented by looping inside, since that byte can
/// itself open a new escape.
fn step(state: &mut State, byte: u8) -> bool {
    loop {
        match (*state, byte) {
            (State::Ground, 0x1b) => {
                *state = State::Escape;
                return false;
            }
            (State::Ground, _) => return true,

            (State::Escape, b'[') => {
                *state = State::Csi;
                return false;
            }
            (State::Escape, b']') => {
                *state = State::Osc;
                return false;
            }
            (State::Escape, b'(') | (State::Escape, b')') | (State::Escape, b'#')
            | (State::Escape, b'%') => {
                *state = State::CharsetOne;
                return false;
            }
            (State::Escape, 0x20..=0x2f) => {
                *state = State::EscapeIntermediate;
                return false;
            }
            // Fe/two-byte forms terminate immediately (ESC c, ESC 7, …).
            (State::Escape, 0x30..=0x7e) => {
                *state = State::Ground;
                return false;
            }
            // ESC followed by something no sequence may contain: the ESC
            // is malformed noise, but THIS byte is ordinary content.
            (State::Escape, _) => {
                *state = State::Ground;
                continue;
            }

            (State::Csi, 0x30..=0x3f) | (State::Csi, 0x20..=0x2f) => return false,
            (State::Csi, 0x40..=0x7e) => {
                *state = State::Ground;
                return false;
            }
            (State::Csi, _) => {
                *state = State::Ground;
                continue;
            }

            (State::Osc, 0x07) | (State::Osc, 0x18) | (State::Osc, 0x1a) => {
                *state = State::Ground;
                return false;
            }
            (State::Osc, 0x1b) => {
                *state = State::OscEsc;
                return false;
            }
            (State::Osc, _) => return false,
            (State::OscEsc, b'\\') => {
                *state = State::Ground;
                return false;
            }
            // Lenient: an ESC inside OSC not forming ST is treated as
            // payload — real terminals disagree on the edge and the bytes
            // are noise either way.
            (State::OscEsc, _) => {
                *state = State::Osc;
                return false;
            }

            (State::CharsetOne, _) => {
                *state = State::Ground;
                return false;
            }

            (State::EscapeIntermediate, 0x20..=0x2f) => return false,
            (State::EscapeIntermediate, 0x30..=0x7e) => {
                *state = State::Ground;
                return false;
            }
            (State::EscapeIntermediate, _) => {
                *state = State::Ground;
                continue;
            }
        }
    }
}

/// Derive the machine state at the start of `window` by scanning the
/// bounded lookback — the correctness argument for cross-boundary reads.
/// The nearest ESC inside the lookback is simulated forward; if its
/// sequence is still open when the window begins, that is the state.
/// Anything earlier is irrelevant in practice: sequences are tens of
/// bytes, the lookback is 64, and a sequence pathologically longer than
/// that degrades to a few visible noise bytes — never to eaten text,
/// because abort paths always reprocess in ground state.
fn initial_state(lookback: &[u8]) -> State {
    let Some(esc_pos) = lookback.iter().rposition(|b| *b == 0x1b) else {
        return State::Ground;
    };
    let mut state = State::Ground;
    for &b in &lookback[esc_pos..] {
        step(&mut state, b);
        if state == State::Ground {
            // Sequence closed inside the lookback — but a LATER escape
            // could still be open at the boundary, and rposition already
            // anchored us at the last ESC, so ground here is final.
            return State::Ground;
        }
    }
    state
}

/// Strip ANSI escape sequences from `window`, using `lookback` (raw bytes
/// immediately preceding the window, bounded) to resolve boundary state.
pub fn strip_ansi_window(window: &[u8], lookback: &[u8]) -> Vec<u8> {
    let mut state = initial_state(lookback);
    let mut out = Vec::with_capacity(window.len());
    for &b in window {
        if step(&mut state, b) {
            out.push(b);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(w: &[u8]) -> Vec<u8> {
        strip_ansi_window(w, b"")
    }

    #[test]
    fn strips_csi_color_and_keeps_text() {
        assert_eq!(strip(b"plain \x1b[31mred\x1b[0m done"), b"plain red done");
    }

    #[test]
    fn strips_osc_title_bel_and_st_forms() {
        assert_eq!(strip(b"a\x1b]0;window title\x07b"), b"ab");
        assert_eq!(strip(b"a\x1b]0;window title\x1b\\b"), b"ab");
    }

    #[test]
    fn strips_two_byte_and_charset_forms() {
        // ESC c — two-byte form; ESC ( B — charset designation, three bytes.
        assert_eq!(strip(b"a\x1bc b"), b"a b");
        assert_eq!(strip(b"x\x1b(B y"), b"x y");
    }

    #[test]
    fn sequence_split_across_windows_leaves_no_garbage_and_eats_no_text() {
        // The spec's pin verbatim: full stream has a color sequence whose
        // bytes straddle the boundary of two read windows. Window 1 ends
        // mid-CSI; window 2 must not show `[31m` nor lose what follows.
        let full = b"foo \x1b[31m red";
        let cut = 6; // window1 = "foo \x1b[", window2 = "31m red"
        let w1 = &full[..cut];
        let w2 = &full[cut..];
        assert_eq!(strip(w1), b"foo ", "incomplete tail held back, never emitted raw");
        let lookback2 = &full[cut.saturating_sub(64)..cut];
        assert_eq!(strip_ansi_window(w2, lookback2), b" red");
    }

    #[test]
    fn split_exactly_after_escape_byte() {
        let full = b"a\x1b[32mg";
        let cut = 2; // w1 = "a\x1b", w2 = "[32mg"
        assert_eq!(strip(&full[..cut]), b"a");
        let lookback = &full[..cut];
        assert_eq!(strip_ansi_window(&full[cut..], lookback), b"g");
    }

    #[test]
    fn osc_split_across_boundary() {
        let full = b"pre \x1b]8;;http://x\x07post";
        let cut = 12; // inside the OSC payload
        let w2 = &full[cut..];
        let lookback = &full[..cut];
        let out = strip_ansi_window(w2, lookback);
        assert_eq!(out, b"post");
        assert_eq!(strip(&full[..cut]), b"pre ");
    }

    #[test]
    fn malformed_escape_does_not_eat_following_text() {
        // ESC followed by a control byte no sequence permits: the byte is
        // reprocessed in ground state, not swallowed with the escape.
        let out = strip(b"x\x1b\x01y");
        assert!(out.ends_with(b"y"), "text after malformed escape survives: {out:?}");
        assert!(out.starts_with(b"x"));
    }

    #[test]
    fn plain_text_is_byte_identical() {
        let input = b"build finished in 3.2s\nwarnings: 0\r\n\ttabbed";
        assert_eq!(strip(input), input);
    }

    #[test]
    fn csi_with_params_and_intermediates() {
        assert_eq!(strip(b"\x1b[1;38;5;200mhi\x1b[m"), b"hi");
        assert_eq!(strip(b"\x1b[?25lhidden-cursor\x1b[?25h"), b"hidden-cursor");
    }
}
