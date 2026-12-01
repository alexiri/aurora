//! Reading the proposed changes written in a comment's text (a fenced block that starts with
//! `suggestion`, as code review tools write them: <code>```suggestion:-3+1</code>, the lines above and
//! below the commented one that the block replaces).
//!
//! Strict on purpose. A platform that states its suggestions is believed instead of this
//! reader; this reader is for a platform that does not, and for a card that must say what a
//! comment about to be posted proposes. A fence with a header it does not fully understand, an
//! unclosed fence, a fence inside another block or a quote is not read as a proposal: what
//! cannot be read is shown as the plain text it is.

/// The most blocks read from one comment.
pub const MAX_BLOCKS: usize = 20;
/// The most lines above or below a header may name.
pub const MAX_LINES: u32 = 100;

/// One proposed change as written in a comment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// Lines above the commented one that the block replaces.
    pub above: u32,
    /// Lines below it.
    pub below: u32,
    /// The replacement, lines joined with `\n` (empty: the lines are deleted).
    pub text: String,
}

/// `Some((above, below))` for the part after `suggestion`: nothing (`0, 0`) or `:-N+M`.
fn header(rest: &str) -> Option<(u32, u32)> {
    let rest = rest.trim_end();
    if rest.is_empty() {
        return Some((0, 0));
    }
    let r = rest.strip_prefix(":-")?;
    let (n, m) = r.split_once('+')?;
    let num = |s: &str| {
        (!s.is_empty() && s.len() <= 3 && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse::<u32>().ok())
            .flatten()
            .filter(|v| *v <= MAX_LINES)
    };
    Some((num(n)?, num(m)?))
}

/// How many lines look like the start of a suggestion fence to a reader more lenient than
/// [`blocks`] (a platform may read an unclosed fence, an indented or quoted one, another header
/// spelling). More of them than [`blocks`] found means the comment may propose more than was
/// read from it.
pub fn possible_fences(body: &str) -> usize {
    body.lines()
        .filter(|l| {
            let t = l.trim_start_matches([' ', '\t', '>']);
            t.starts_with("```")
                && t.trim_start_matches('`')
                    .to_ascii_lowercase()
                    .trim_start()
                    .starts_with("suggestion")
        })
        .count()
}

/// The proposed changes a comment's text writes, in order. A fence opens at the start of a
/// line (up to three spaces), has three or more backticks and the word `suggestion` in lower
/// case with a header in the usual form; it ends at a line of at least as many backticks. Any
/// other fenced block is skipped whole, so a `suggestion` inside it is not read.
pub fn blocks(body: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut lines = body.lines().map(|l| l.strip_suffix('\r').unwrap_or(l));
    while let Some(line) = lines.next() {
        let indent = line.len() - line.trim_start_matches(' ').len();
        let t = line.trim_start_matches(' ');
        if indent > 3 || !t.starts_with("```") {
            continue;
        }
        let ticks = t.bytes().take_while(|b| *b == b'`').count();
        let info = &t[ticks..];
        let parsed = info
            .strip_prefix("suggestion")
            .and_then(header)
            .filter(|_| !info.contains('`'));
        let mut text = Vec::new();
        let mut closed = false;
        for l in lines.by_ref() {
            let lt = l.trim_start_matches(' ');
            let n = lt.bytes().take_while(|b| *b == b'`').count();
            if n >= ticks && lt[n..].trim().is_empty() && l.len() - lt.len() <= 3 {
                closed = true;
                break;
            }
            text.push(l);
        }
        if let (Some((above, below)), true) = (parsed, closed)
            && out.len() < MAX_BLOCKS
        {
            out.push(Block {
                above,
                below,
                text: text.join("\n"),
            });
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::panic, clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn one(body: &str) -> Block {
        let mut b = blocks(body);
        assert_eq!(b.len(), 1, "{body:?}");
        b.remove(0)
    }

    #[test]
    fn the_forms_review_tools_write() {
        let b = one("Try:\n```suggestion:-0+0\nfoo()\n```\n");
        assert_eq!((b.above, b.below, b.text.as_str()), (0, 0, "foo()"));
        let b = one("```suggestion:-2+1\na\n  b\n```");
        assert_eq!((b.above, b.below, b.text.as_str()), (2, 1, "a\n  b"));
        let b = one("```suggestion\nx\n```");
        assert_eq!((b.above, b.below), (0, 0));
        // An empty block deletes the lines.
        assert_eq!(one("```suggestion:-0+0\n```").text, "");
        // CRLF comments, four backticks around a block that contains three.
        assert_eq!(one("```suggestion:-0+0\r\nx\r\n```\r\n").text, "x");
        assert_eq!(
            one("````suggestion:-0+0\na\n```\nb\n````").text,
            "a\n```\nb"
        );
        // Two blocks, in order.
        let two = blocks("```suggestion:-0+0\none\n```\nand\n```suggestion:-1+0\ntwo\n```");
        assert_eq!(two.len(), 2);
        assert_eq!((two[1].above, two[1].text.as_str()), (1, "two"));
    }

    #[test]
    fn what_is_not_fully_understood_is_not_a_proposal() {
        for body in [
            "```suggestion:-0+0\nunclosed",
            "```Suggestion:-0+0\nx\n```",
            "```suggestion:+1-0\nx\n```",
            "```suggestion:-101+0\nx\n```",
            "```suggestion:-1+\nx\n```",
            "```suggestion:--1+0\nx\n```",
            "```suggestion :-0+0\nx\n```",
            "```suggestion:-0+0 ```\nx\n```",
            "    ```suggestion:-0+0\nx\n```",
            "> ```suggestion:-0+0\n> x\n> ```",
            "```text\n```suggestion:-0+0\nx\n```\n```",
            "just text suggestion:-0+0",
        ] {
            assert!(blocks(body).is_empty(), "{body:?}");
        }
        // A block that ends the quote of another is read once, from where it really starts.
        assert_eq!(
            blocks("```diff\n-a\n```\n```suggestion:-0+0\nb\n```").len(),
            1
        );
    }

    #[test]
    fn a_comment_cannot_make_more_than_the_cap() {
        let body = "```suggestion:-0+0\nx\n```\n".repeat(MAX_BLOCKS + 5);
        assert_eq!(blocks(&body).len(), MAX_BLOCKS);
    }
}
