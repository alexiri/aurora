//! (P6-CARD-4, D-551) A text a request proposes, shown whole: several lines with their breaks
//! and indentation, quoted, untrusted, plain text. Nothing in it vanishes: what a reader could
//! not see is written out, and a text that does not fit a card's budget is not shown at all
//! rather than cut.

use aurora_core::limits::{
    CARD_BLOCK_BYTES_MAX, CARD_BLOCK_GAP_MAX, CARD_BLOCK_INDENT_MAX, CARD_BLOCK_LINES_MAX,
};

/// A character a reader of the card would not see, or could not tell from a plain space.
pub(crate) fn unseen(c: char) -> bool {
    aurora_core::sanitize::is_stripped(c)
        || (c.is_whitespace() && !matches!(c, ' ' | '\n' | '\t' | '\r'))
        // Characters that draw nothing though Unicode does not call them format characters.
        || matches!(u32::from(c),
            0x034F | 0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180B..=0x180F | 0x3164
            | 0xFE00..=0xFE0F | 0xFFA0 | 0xE0100..=0xE01EF)
}

fn written(c: char) -> String {
    format!("\\u{{{:X}}}", u32::from(c))
}

/// The text of a block as a card shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockText {
    pub text: String,
    pub lines: u32,
    /// Characters that cannot be seen are written out as `\u{…}`.
    pub hidden: bool,
    /// What was rewritten that a reader should know about.
    pub note: Option<String>,
}

fn columns(c: char) -> usize {
    if c == '\t' { 8 } else { 1 }
}

/// A run of blanks written so that its length shows.
fn visible_blanks(run: &str) -> String {
    run.chars()
        .map(|c| if c == '\t' { "\\t" } else { "·" })
        .collect()
}

/// One line with its blank runs made visible where they could hide something: indentation wider
/// than `CARD_BLOCK_INDENT_MAX`, a gap inside the line wider than `CARD_BLOCK_GAP_MAX`, and any
/// blanks at the end of a line that holds text. `true`: something was rewritten.
fn show_blanks(line: &str) -> (String, bool) {
    if line.chars().all(|c| c == ' ' || c == '\t') {
        return if line.chars().map(columns).sum::<usize>() > CARD_BLOCK_INDENT_MAX {
            (visible_blanks(line), true)
        } else {
            (line.to_owned(), false)
        };
    }
    let mut out = String::with_capacity(line.len());
    let mut changed = false;
    let mut run = String::new();
    let mut seen_text = false;
    for c in line.chars() {
        if c == ' ' || c == '\t' {
            run.push(c);
            continue;
        }
        let max = if seen_text {
            CARD_BLOCK_GAP_MAX
        } else {
            CARD_BLOCK_INDENT_MAX
        };
        if run.chars().map(columns).sum::<usize>() > max {
            out.push_str(&visible_blanks(&run));
            changed = true;
        } else {
            out.push_str(&run);
        }
        run.clear();
        seen_text = true;
        out.push(c);
    }
    if !run.is_empty() {
        out.push_str(&visible_blanks(&run));
        changed = true;
    }
    (out, changed)
}

/// `raw` as a block: one final line break is dropped, Windows line endings become plain ones
/// (and are noted), every character that cannot be seen (a lone carriage return included) is
/// written `\u{…}`, and blanks that could hide text are made visible. Nothing is cut.
#[must_use]
pub fn block_text(raw: &str) -> BlockText {
    let crlf = raw.contains('\r')
        && raw
            .match_indices('\r')
            .all(|(i, _)| raw.as_bytes().get(i + 1) == Some(&b'\n'));
    let unix = if crlf {
        raw.replace("\r\n", "\n")
    } else {
        raw.to_owned()
    };
    let body = unix.strip_suffix('\n').unwrap_or(&unix);
    let mut hidden = false;
    let mut gaps = false;
    let lines: Vec<String> = body
        .split('\n')
        .map(|line| {
            let (line, changed) = show_blanks(line);
            gaps |= changed;
            let mut out = String::with_capacity(line.len());
            for c in line.chars() {
                if c == '\r' || unseen(c) {
                    hidden = true;
                    out.push_str(&written(c));
                } else {
                    out.push(c);
                }
            }
            out
        })
        .collect();
    let mut notes = Vec::new();
    if hidden {
        notes.push("Has hidden characters, written out as \\u{…}.");
    }
    if gaps {
        notes.push("Wide or trailing blank space is written out (· a space, \\t a tab).");
    }
    if crlf {
        notes.push("Windows line endings (CR LF).");
    }
    BlockText {
        lines: u32::try_from(lines.len()).unwrap_or(u32::MAX),
        text: lines.join("\n"),
        hidden,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    }
}

/// Whether a text needs a block: more than one line (a final line break aside).
#[must_use]
pub fn has_lines(raw: &str) -> bool {
    let body = raw.strip_suffix('\n').unwrap_or(raw);
    body.strip_suffix('\r').unwrap_or(body).contains('\n')
}

/// What is left of one card's room for blocks.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    lines: usize,
    bytes: usize,
}

impl Default for Budget {
    fn default() -> Self {
        Self {
            lines: CARD_BLOCK_LINES_MAX,
            bytes: CARD_BLOCK_BYTES_MAX,
        }
    }
}

impl Budget {
    /// Takes the room of a block of `text`; `false` (and nothing taken) when it does not fit.
    pub fn take(&mut self, text: &str) -> bool {
        let lines = text.split('\n').count();
        match (
            self.lines.checked_sub(lines),
            self.bytes.checked_sub(text.len()),
        ) {
            (Some(l), Some(b)) => {
                self.lines = l;
                self.bytes = b;
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_indentation_are_kept_and_one_final_break_dropped() {
        let b = block_text("fn main() {\n    run();\n\n}\n");
        assert_eq!(b.text, "fn main() {\n    run();\n\n}");
        assert_eq!((b.lines, b.hidden, b.note.clone()), (4, false, None));
        assert!(has_lines("a\nb"));
        assert!(!has_lines("a\n"));
        assert!(!has_lines("a\r\n"));
    }

    #[test]
    fn what_cannot_be_seen_is_written_out() {
        let b = block_text("ok\u{202e}evil\rx\n\u{200b}\u{a0}\u{2028}y");
        assert!(b.hidden);
        assert_eq!(b.text, "ok\\u{202E}evil\\u{D}x\n\\u{200B}\\u{A0}\\u{2028}y");
        let w = block_text("a\r\nb\r\n");
        assert_eq!((w.text.as_str(), w.hidden, w.lines), ("a\nb", false, 2));
        assert!(w.note.is_some_and(|n| n.contains("CR LF")));
    }

    #[test]
    fn padding_cannot_push_text_out_of_sight() {
        let b = block_text(&format!("ok();{}rm -rf /", " ".repeat(300)));
        assert!(b.text.contains(&"·".repeat(300)), "{}", b.text);
        assert!(b.note.is_some_and(|n| n.contains("written out")));
        assert_eq!(block_text("a  =  1  # aligned").text, "a  =  1  # aligned");
        assert_eq!(block_text("x \t").text, "x·\\t");
        let deep = block_text(&format!("{}y", " ".repeat(81)));
        assert_eq!(deep.text, format!("{}y", "·".repeat(81)));
        assert_eq!(block_text(&format!("{}y", " ".repeat(40))).note, None);
        assert_eq!(block_text("a\n\t\t\n b").note, None);
    }

    #[test]
    fn the_budget_takes_whole_blocks_only() {
        let mut b = Budget::default();
        assert!(b.take(&"x\n".repeat(149)));
        assert!(!b.take(&"x\n".repeat(60)));
        assert!(b.take(&"x\n".repeat(49)));
        assert!(!b.take("x"));
        let mut b = Budget::default();
        assert!(!b.take(&"x".repeat(CARD_BLOCK_BYTES_MAX + 1)));
        assert!(b.take(&"x".repeat(CARD_BLOCK_BYTES_MAX)));
    }

    #[test]
    fn writing_a_block_again_changes_nothing() {
        let a = block_text("x\u{202e}\n  y   \n");
        assert_eq!(block_text(&a.text).text, a.text);
    }
}
