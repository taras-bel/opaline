//! Minimal VT screen emulator for the terminal tab.
//!
//! The PTY sends a byte stream with control sequences; rendering it as raw
//! text (ANSI stripped) breaks progress bars, line editing and full-screen
//! programs. This keeps a character grid instead: printable text is written
//! at the cursor, and the common VT100/xterm controls move or erase it.
//!
//! Implemented: CR, LF, BS, TAB, BEL, ESC 7/8 (save/restore), CSI A/B/C/D/H/f/
//! G/d/J/K/m/s/u, OSC titles (ignored), charset switches (ignored). Colors are
//! parsed and discarded for now (the grid stores one style bit: reverse video
//! for the cursor is drawn by the UI, not stored here).

const SCROLLBACK_MAX: usize = 2000;

#[derive(Clone)]
pub struct Vt {
    rows: usize,
    cols: usize,
    grid: Vec<Vec<char>>,
    row: usize,
    col: usize,
    saved: (usize, usize),
    /// Finished lines scrolled off the top (oldest first).
    scrollback: Vec<String>,
    state: State,
    seq: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    Csi,
    Osc,
    /// ESC ( ) charset designation: one more byte is consumed.
    Charset,
}

impl Vt {
    pub fn new(rows: usize, cols: usize) -> Self {
        Self {
            rows: rows.max(1),
            cols: cols.max(1),
            grid: vec![vec![' '; cols.max(1)]; rows.max(1)],
            row: 0,
            col: 0,
            saved: (0, 0),
            scrollback: Vec::new(),
            state: State::Ground,
            seq: String::new(),
        }
    }

    pub fn rows(&self) -> usize {
        self.rows
    }
    pub fn cols(&self) -> usize {
        self.cols
    }
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }
    pub fn scrollback(&self) -> &[String] {
        &self.scrollback
    }

    /// One visible line with trailing blanks trimmed.
    pub fn line(&self, r: usize) -> String {
        let s: String = self.grid[r].iter().collect();
        s.trim_end().to_string()
    }

    /// All visible lines.
    pub fn lines(&self) -> Vec<String> {
        (0..self.rows).map(|r| self.line(r)).collect()
    }

    /// Feed a chunk of PTY output.
    pub fn feed(&mut self, text: &str) {
        for c in text.chars() {
            self.feed_char(c);
        }
    }

    fn feed_char(&mut self, c: char) {
        match self.state {
            State::Ground => self.ground(c),
            State::Escape => self.escape(c),
            State::Csi => self.csi(c),
            State::Osc => {
                // OSC payload ends with BEL or ST (ESC \).
                if c == '\u{7}' {
                    self.state = State::Ground;
                } else if c == '\u{1b}' {
                    // Keep in Osc: the next '\\' finishes it; a lone ESC stays.
                    self.state = State::Osc;
                }
                if self.seq.ends_with('\u{1b}') && c == '\\' {
                    self.state = State::Ground;
                    self.seq.clear();
                } else {
                    self.seq.push(c);
                }
            }
            State::Charset => self.state = State::Ground,
        }
    }

    fn ground(&mut self, c: char) {
        match c {
            '\u{1b}' => {
                self.seq.clear();
                self.state = State::Escape;
            }
            '\r' => self.col = 0,
            '\n' => self.newline(),
            '\u{8}' => {
                // Backspace never leaves the line.
                self.col = self.col.saturating_sub(1);
            }
            '\t' => {
                self.col = ((self.col / 8 + 1) * 8).min(self.cols - 1);
            }
            '\u{7}' => {}
            c if (c as u32) < 32 => {}
            c => self.put(c),
        }
    }

    fn escape(&mut self, c: char) {
        match c {
            '[' => {
                self.seq.clear();
                self.state = State::Csi;
            }
            ']' => {
                self.seq.clear();
                self.state = State::Osc;
            }
            '(' | ')' | '*' | '+' => self.state = State::Charset,
            '7' => {
                self.saved = (self.row, self.col);
                self.state = State::Ground;
            }
            '8' => {
                (self.row, self.col) = self.saved;
                self.state = State::Ground;
            }
            _ => self.state = State::Ground,
        }
    }

    fn csi(&mut self, c: char) {
        // Parameter bytes 0-9 ; : ? and intermediates; final byte @..~.
        if ('@'..='~').contains(&c) {
            let params: Vec<u32> = self
                .seq
                .trim_start_matches(['?', '>', '<', '!'])
                .split(';')
                .map(|p| p.parse().unwrap_or(0))
                .collect();
            let n = params.first().copied().unwrap_or(0);
            let n = if n == 0 { 1 } else { n } as usize;
            match c {
                'A' => self.row = self.row.saturating_sub(n),
                'B' => self.row = (self.row + n).min(self.rows - 1),
                'C' => self.col = (self.col + n).min(self.cols - 1),
                'D' => self.col = self.col.saturating_sub(n),
                'E' => {
                    self.row = (self.row + n).min(self.rows - 1);
                    self.col = 0;
                }
                'F' => {
                    self.row = self.row.saturating_sub(n);
                    self.col = 0;
                }
                'G' => self.col = n.saturating_sub(1).min(self.cols - 1),
                'd' => self.row = n.saturating_sub(1).min(self.rows - 1),
                'H' | 'f' => {
                    let r = params.first().copied().unwrap_or(0) as usize;
                    let c = params.get(1).copied().unwrap_or(0) as usize;
                    self.row = r.saturating_sub(1).min(self.rows - 1);
                    self.col = c.saturating_sub(1).min(self.cols - 1);
                }
                'J' => self.erase_display(params.first().copied().unwrap_or(0)),
                'K' => self.erase_line(params.first().copied().unwrap_or(0)),
                's' => self.saved = (self.row, self.col),
                'u' => {
                    (self.row, self.col) = self.saved;
                }
                'm' | 'h' | 'l' | 'r' | 'q' | 'n' | 't' | 'g' => {}
                _ => {}
            }
            self.state = State::Ground;
        } else {
            self.seq.push(c);
        }
    }

    fn put(&mut self, c: char) {
        if self.col >= self.cols {
            self.col = 0;
            self.newline();
        }
        self.grid[self.row][self.col] = c;
        self.col += 1;
    }

    fn newline(&mut self) {
        if self.row + 1 >= self.rows {
            self.scroll_up();
        } else {
            self.row += 1;
        }
    }

    fn scroll_up(&mut self) {
        let top = self.line(0);
        self.scrollback.push(top);
        if self.scrollback.len() > SCROLLBACK_MAX {
            self.scrollback.remove(0);
        }
        self.grid.remove(0);
        self.grid.push(vec![' '; self.cols]);
    }

    fn erase_line(&mut self, mode: u32) {
        match mode {
            1 => {
                for c in 0..=self.col.min(self.cols - 1) {
                    self.grid[self.row][c] = ' ';
                }
            }
            2 => self.grid[self.row] = vec![' '; self.cols],
            _ => {
                for c in self.col..self.cols {
                    self.grid[self.row][c] = ' ';
                }
            }
        }
    }

    fn erase_display(&mut self, mode: u32) {
        match mode {
            1 => {
                for r in 0..self.row {
                    self.grid[r] = vec![' '; self.cols];
                }
                self.erase_line(1);
            }
            2 | 3 => {
                for r in 0..self.rows {
                    self.grid[r] = vec![' '; self.cols];
                }
            }
            _ => {
                self.erase_line(0);
                for r in self.row + 1..self.rows {
                    self.grid[r] = vec![' '; self.cols];
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vt(rows: usize, cols: usize, input: &str) -> Vt {
        let mut v = Vt::new(rows, cols);
        v.feed(input);
        v
    }

    #[test]
    fn plain_text_and_line_feeds() {
        let v = vt(4, 20, "hello\r\nworld");
        assert_eq!(v.lines()[0], "hello");
        assert_eq!(v.lines()[1], "world");
        assert_eq!(v.cursor(), (1, 5));
    }

    #[test]
    fn carriage_return_overwrites() {
        let v = vt(3, 20, "hello\rHE");
        assert_eq!(v.lines()[0], "HEllo");
    }

    #[test]
    fn backspace_moves_left_only() {
        let v = vt(2, 10, "abc\u{8}\u{8}\u{8}\u{8}X");
        assert_eq!(v.lines()[0], "Xbc");
    }

    #[test]
    fn wrapping_advances_to_next_row() {
        let v = vt(3, 4, "abcdef");
        assert_eq!(v.lines()[0], "abcd");
        assert_eq!(v.lines()[1], "ef");
        assert_eq!(v.cursor(), (1, 2));
    }

    #[test]
    fn scrolling_keeps_history() {
        let mut v = Vt::new(3, 10);
        v.feed("1\r\n2\r\n3\r\n4");
        assert_eq!(v.lines(), vec!["2", "3", "4"]);
        assert_eq!(v.scrollback(), &["1".to_string()]);
    }

    #[test]
    fn cursor_moves_and_positioning() {
        let v = vt(5, 10, "abc\u{1b}[2D\u{1b}[1B\u{1b}[H\u{1b}[3;4HX");
        assert_eq!(v.lines()[2], "   X");
        assert_eq!(v.cursor(), (2, 4));
    }

    #[test]
    fn erase_line_and_display() {
        let v = vt(3, 8, "abcdef\r\nghij\r\u{1b}[K");
        assert_eq!(v.lines()[1], "");
        let v = vt(3, 8, "abcdef\u{1b}[2J");
        assert_eq!(v.lines(), vec!["", "", ""]);
        let v = vt(3, 8, "abcdef\rXY\u{1b}[1K");
        assert_eq!(v.lines()[0], "   def");
    }

    #[test]
    fn sgr_and_osc_are_ignored() {
        let v = vt(2, 20, "\u{1b}[31mred\u{1b}[0m\u{1b}]0;title\u{7}!");
        assert_eq!(v.lines()[0], "red!");
    }

    #[test]
    fn save_and_restore_cursor() {
        let v = vt(4, 10, "\u{1b}[2;3H\u{1b}7\u{1b}[1;1Hrestored\u{1b}8X");
        assert_eq!(v.cursor(), (1, 3));
        assert_eq!(v.lines()[0], "restored");
        assert_eq!(v.lines()[1], "  X");
    }

    #[test]
    fn tabs_advance_to_tab_stops() {
        let v = vt(2, 20, "a\tb");
        assert_eq!(v.lines()[0], "a       b");
    }

    #[test]
    fn blinking_progress_bar_rewrites_one_line() {
        // Typical progress output: percentages redrawn with \r.
        let mut v = Vt::new(2, 30);
        for pct in [10, 50, 100] {
            v.feed(&format!("\rprogress {pct:>3}%"));
        }
        assert_eq!(v.lines()[0], "progress 100%");
        assert_eq!(v.lines()[1], "");
    }

    #[test]
    fn unknown_sequences_do_not_panic_or_print() {
        let v = vt(2, 10, "a\u{1b}[?25lb\u{1b}(Bc\u{1b}[5;q");
        assert_eq!(v.lines()[0], "abc");
    }

    #[test]
    fn long_stream_stays_bounded() {
        let mut v = Vt::new(5, 20);
        for i in 0..5000 {
            v.feed(&format!("line {i}\r\n"));
        }
        assert_eq!(v.rows(), 5);
        assert!(v.scrollback().len() <= SCROLLBACK_MAX);
        // The final CRLF leaves the cursor on a fresh bottom row.
        assert_eq!(v.lines()[3], "line 4999");
        assert_eq!(v.lines()[4], "");
    }
}
