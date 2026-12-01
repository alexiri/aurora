//! Reading the proposed changes written in a comment's text (a fenced block that starts with
//! `suggestion`, as code review tools write them: <code>```suggestion:-3+1</code>, the lines above and
//! below the commented one that the block replaces).
//!
//! Strict on purpose. A platform that states its suggestions is believed instead of this
//! reader; this reader is for a platform that does not, and for a card that must say what a
//! comment about to be posted proposes. A fence with a header it does not fully understand, an
//! unclosed fence, a fence inside another block or a quote is not read as a proposal: what
//! cannot be read is shown as the plain text it is, and [`unread`] says that it is there.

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

/// The lines of a text at `\n` and `\r\n`. A lone `\r` is no line end: a code review platform
/// checked on a real server makes no suggestion of a fence whose lines end with one.
fn md_lines(body: &str) -> Vec<&str> {
    body.lines().collect()
}

/// `(fence character, its count, the indent)` when `line` opens or closes a fenced block:
/// up to three spaces, then three or more backticks or tildes.
fn fence(line: &str) -> Option<(u8, usize, usize)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    let t = &line[indent..];
    let c = *t.as_bytes().first()?;
    if indent > 3 || !matches!(c, b'`' | b'~') {
        return None;
    }
    let n = t.bytes().take_while(|b| *b == c).count();
    (n >= 3).then_some((c, n, indent))
}

/// The proposed changes a comment's text writes, in order, with the line each opens on. A
/// fence opens at the start of a line (up to three spaces), has three or more backticks or
/// tildes and the word `suggestion` in lower case with a header in the usual form; it ends at
/// a line of at least as many of the same character. The text loses as many leading spaces as
/// the fence was indented, as Markdown reads it. Any other fenced block is skipped whole, so a
/// `suggestion` inside it is not read.
fn read(body: &str) -> Vec<(usize, Block)> {
    let mut out = Vec::new();
    let lines = md_lines(body);
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        let Some((c, n, indent)) = fence(line) else {
            continue;
        };
        let opened_at = i - 1;
        let info = &line[indent + n..];
        // A backtick line whose info has a backtick opens no block: it is text.
        if c == b'`' && info.contains('`') {
            continue;
        }
        let parsed = info.strip_prefix("suggestion").and_then(header);
        let mut text = Vec::new();
        let mut closed = false;
        while i < lines.len() {
            let l = lines[i];
            i += 1;
            if let Some((lc, ln, li)) = fence(l)
                && lc == c
                && ln >= n
                && l[li + ln..].trim_matches([' ', '\t']).is_empty()
            {
                closed = true;
                break;
            }
            let strip = l.len() - l.trim_start_matches(' ').len();
            text.push(&l[strip.min(indent)..]);
        }
        if let (Some((above, below)), true) = (parsed, closed) {
            out.push((
                opened_at,
                Block {
                    above,
                    below,
                    text: text.join("\n"),
                },
            ));
        }
    }
    out
}

/// The proposed changes a comment's text writes, in order (at most [`MAX_BLOCKS`]); see
/// [`read`] for what counts.
pub fn blocks(body: &str) -> Vec<Block> {
    read(body)
        .into_iter()
        .take(MAX_BLOCKS)
        .map(|(_, b)| b)
        .collect()
}

/// Whether a line could start a suggestion to a reader more lenient than [`blocks`]: anywhere
/// in it (after quote, list or footnote markers, or blanks), three or more backticks or tildes
/// and then, past blanks, `suggestion` in any case (a platform may read an unclosed fence, an
/// indented, quoted or listed one, and `suggestion` after a blank).
fn looks_like_one(line: &str) -> bool {
    let b = line.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if !matches!(c, b'`' | b'~') {
            i += 1;
            continue;
        }
        let run = b[i..].iter().take_while(|x| **x == c).count();
        let rest = line[i + run..].trim_start();
        if run >= 3
            && rest
                .get(..10)
                .is_some_and(|w| w.eq_ignore_ascii_case("suggestion"))
        {
            return true;
        }
        i += run;
    }
    false
}

/// Whether the text has a raw HTML `pre` or `code` tag with an attribute: a platform may make a
/// suggestion of `<pre lang="suggestion">` and `<code class="language-suggestion">` (the value
/// may be written with entities, so any attribute counts).
fn html_code_tag(body: &str) -> bool {
    let low = body.to_ascii_lowercase();
    ["<pre", "<code"].iter().any(|tag| {
        low.match_indices(tag).any(|(at, _)| {
            let rest = &low[at + tag.len()..];
            rest.starts_with(|c: char| c.is_ascii_whitespace() || c == '/')
                && rest
                    .split('>')
                    .next()
                    .is_some_and(|attrs| attrs.contains('='))
        })
    })
}

/// Whether the comment has text a more lenient reader may take for a suggestion that
/// [`blocks`] did not read (or read past its cap): a fence-like line it did not open a block
/// on, or a raw HTML code tag. The comment may then propose more than was read from it, and a
/// reader must be told so.
pub fn unread(body: &str) -> bool {
    let read: Vec<usize> = read(body)
        .into_iter()
        .take(MAX_BLOCKS)
        .map(|(at, _)| at)
        .collect();
    html_code_tag(body)
        || md_lines(body)
            .iter()
            .enumerate()
            .any(|(at, l)| looks_like_one(l) && !read.contains(&at))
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
        // What is past the cap is said to be unread.
        assert!(unread(&body));
        assert!(!unread(&"```suggestion:-0+0\nx\n```\n".repeat(MAX_BLOCKS)));
    }

    /// (FIX-324 review) A real platform's own reading: tilde fences, the fence's indent taken
    /// off the text, a tilde fence hiding a backtick one, a lone `\r` no line end.
    #[test]
    fn the_text_is_read_as_markdown_reads_it() {
        let b = one("~~~suggestion:-0+1\nx\ny\n~~~");
        assert_eq!((b.below, b.text.as_str()), (1, "x\ny"));
        assert!(blocks("note\r```suggestion:-0+0\rlone\r```").is_empty());
        assert_eq!(
            one("  ```suggestion:-0+0\n  two\n    four\n one\n  ```").text,
            "two\n  four\none"
        );
        // A backtick line inside a tilde block is code; a tilde line does not close backticks.
        assert!(blocks("~~~\n```suggestion:-0+0\nx\n```\n~~~").is_empty());
        assert_eq!(one("```suggestion:-0+0\na\n~~~\n```").text, "a\n~~~");
    }

    /// (FIX-324 review) Every line a lenient reader may take for a suggestion and the strict
    /// one did not read is reported: a card can then say the comment may hold more.
    #[test]
    fn a_fence_the_strict_reader_skips_is_reported() {
        for body in [
            "```suggestion:-0+0\nunclosed",
            "```Suggestion:-0+0\nx\n```",
            "```suggestion:+1-0\nx\n```",
            "``` suggestion:-0+0\nx\n```",
            "    ```suggestion:-0+0\nx\n```",
            "> ```suggestion:-0+0\n> x\n> ```",
            "- ```suggestion:-0+0\n  x\n  ```",
            "1. ```suggestion:-0+0\n   x\n   ```",
            "\t```suggestion\nx\n```",
            "~~~ SUGGESTION\nx\n~~~",
            "[^1]: ```suggestion\n    x\n    ```",
            // A harmless block read, the real one hidden in a list: still reported.
            "~~~\n```suggestion:-0+0\nharmless\n```\n~~~\n- ```suggestion:-0+0\n  evil\n  ```",
            // Raw HTML a platform makes a suggestion of, in any spelling of the value.
            "<pre lang=\"suggestion\"><code>evil</code></pre>",
            "<PRE\nLANG=\"&#115;uggestion\">evil</PRE>",
            "<pre><code class=\"language-suggestion\">evil</code></pre>",
            "```suggestion\nok\n```\n<code data-x=1>evil</code>",
        ] {
            assert!(unread(body), "{body:?}");
        }
        for body in [
            "```suggestion:-1+1\nx\n```",
            "~~~suggestion\nx\n~~~",
            "<pre>plain</pre> and <code>inline</code> and a <preview=1>",
            "just text",
        ] {
            assert!(!unread(body), "{body:?}");
        }
    }
}
