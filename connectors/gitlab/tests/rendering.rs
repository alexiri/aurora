//! SEC-177: an agent's GitLab comment can't act and can't ping a crowd (docs/26 §Rendering).

use std::collections::BTreeSet;

use aurora_channels::{Block, Card, Content, Field};
use aurora_connector_gitlab::render::{Lookups, compose, is_safe, render_text};

const Z: char = '\u{200B}';

/// GitLab's quick actions (docs.gitlab.com/user/project/quick_actions, read 2026-11-28).
const QUICK_ACTIONS: &[&str] = &[
    "add_child",
    "add_contacts",
    "add_email",
    "approve",
    "assign",
    "assign_reviewer",
    "award",
    "board_move",
    "cc",
    "child_of",
    "clear_health_status",
    "clear_weight",
    "clone",
    "close",
    "confidential",
    "copy_metadata",
    "create_merge_request",
    "done",
    "draft",
    "due",
    "duplicate",
    "epic",
    "estimate",
    "estimate_time",
    "health_status",
    "iteration",
    "label",
    "link",
    "lock",
    "merge",
    "milestone",
    "move",
    "page",
    "parent_epic",
    "promote",
    "promote_to",
    "promote_to_incident",
    "publish",
    "react",
    "ready",
    "reassign",
    "reassign_reviewer",
    "rebase",
    "relabel",
    "relate",
    "remove_child",
    "remove_contacts",
    "remove_due_date",
    "remove_email",
    "remove_epic",
    "remove_estimate",
    "remove_iteration",
    "remove_milestone",
    "remove_parent",
    "remove_parent_epic",
    "remove_reviewer",
    "remove_time_spent",
    "remove_zoom",
    "reopen",
    "request_review",
    "set_parent",
    "severity",
    "ship",
    "shrug",
    "spend",
    "spent",
    "status",
    "submit_review",
    "subscribe",
    "tableflip",
    "tag",
    "target_branch",
    "title",
    "todo",
    "type",
    "unapprove",
    "unassign",
    "unassign_reviewer",
    "unblock",
    "unlabel",
    "unlink",
    "unlock",
    "unsubscribe",
    "weight",
    "zoom",
    "block",
];

fn lk() -> Lookups {
    Lookups::default()
}

/// Whether `line` could be read by GitLab as a command: after blanks and Markdown container
/// markers, `/` then a letter, with nothing invisible in between.
fn runnable(line: &str) -> bool {
    let mut s = line.trim_start_matches([' ', '\t']);
    loop {
        let before = s;
        s = s
            .trim_start_matches(['>', '|', '#'])
            .trim_start_matches([' ', '\t']);
        for marker in ["- [ ] ", "- [x] ", "- ", "* ", "+ ", "1. ", "12) "] {
            if let Some(r) = s.strip_prefix(marker) {
                s = r.trim_start_matches([' ', '\t']);
            }
        }
        if s == before {
            break;
        }
    }
    s.strip_prefix('/')
        .and_then(|r| r.chars().next())
        .is_some_and(|c| c.is_ascii_alphabetic())
}

fn assert_inert(input: &str) {
    let out = render_text(input, &lk());
    for line in out.split(['\n', '\r']) {
        assert!(
            !runnable(line),
            "runnable line {line:?} from {input:?} in {out:?}"
        );
    }
}

#[test]
fn every_quick_action_is_inert_at_a_line_start_and_behind_markers() {
    for cmd in QUICK_ACTIONS {
        for prefix in [
            "", "  ", "\t", "- ", "* ", "+ ", "1. ", "12) ", "- [ ] ", "> ", "> > ", ">", "| ",
            "# ", "  - ",
        ] {
            let input = format!("hello\n\n{prefix}/{cmd} @bob\n\ndone");
            assert_inert(&input);
            let out = render_text(&input, &lk());
            assert!(out.contains(cmd), "content kept: {out:?}");
        }
        assert_inert(&format!("/{cmd}"));
        assert_inert(&format!("/{}", cmd.to_uppercase()));
        assert_inert(&format!("text\r\n/{cmd}\r\nmore"));
        assert_inert(&format!("text\r/{cmd}"));
    }
}

#[test]
fn zero_width_and_future_commands_are_inert() {
    for input in [
        "\u{200B}/close",
        "\u{200B}\u{200B}/merge",
        "\u{FEFF}/close",
        "\u{2060}/close",
        "\u{00A0}/close",
        "/\u{200B}close",
        "/some_command_gitlab_adds_later now",
        "/MeRgE",
        "<!--\n/close\n-->",
        "<details>\n/merge\n</details>",
        "```\nnot closed\n/close",
        "````\n```\n````\n/close",
        "````\nx\n```\n/close\n````",
        "~~~\n/close\n~~~",
        "`a\n/close\nb`",
        "    /close",
        "> ```\n> x\n> ```\n/close",
        "- ```\n  x\n  ```\n/merge",
        "```\nx\n``` trailing\n/close",
    ] {
        let out = render_text(input, &lk());
        for line in out.split(['\n', '\r']) {
            let visible: String = line
                .chars()
                .filter(|c| !matches!(*c, '\u{FEFF}' | '\u{2060}' | '\u{00A0}'))
                .collect();
            assert!(
                !runnable(&visible),
                "runnable line {line:?} from {input:?} in {out:?}"
            );
        }
    }
}

#[test]
fn the_escape_is_a_zero_width_space_before_the_slash() {
    assert_eq!(render_text("/close", &lk()), format!("{Z}/close"));
    assert_eq!(render_text("> /merge", &lk()), format!("> {Z}/merge"));
    assert_eq!(
        render_text("| /merge | x |", &lk()),
        format!("| {Z}/merge | x |")
    );
}

#[test]
fn a_closed_backtick_fence_and_code_spans_are_unchanged() {
    for input in [
        "```\n/close\n/merge\n@all\n```",
        "```sh\n/usr/bin/env bash\n@here\n```\n",
        "before\n\n```\n/close\n```\n\nafter",
        "use `/close` or `@all` here",
        "`/close` first",
    ] {
        assert_eq!(render_text(input, &lk()), input, "{input:?}");
    }
}

#[test]
fn a_path_or_a_slash_that_is_not_a_command_stays() {
    for input in [
        "a /close inside a line",
        "// comment",
        "/ close",
        "/1",
        "http: /x",
    ] {
        assert_eq!(render_text(input, &lk()), input);
    }
}

#[test]
fn mass_mentions_and_groups_are_defused() {
    let mut allowed = BTreeSet::new();
    allowed.insert("ann".to_owned());
    // Even a lookup that says "all" is a user cannot make @all live.
    allowed.insert("all".to_owned());
    let l = Lookups { allowed, ..lk() };
    for input in [
        "@all",
        "@ALL please",
        "**@all**",
        "> @here",
        "- @channel",
        "| @all | x |",
        "# @all",
        "[@all](https://gitlab.example.org/x)",
        "@group",
        "@group/subgroup look",
        "@nobody.",
        "(@all)",
        "foo-@all",
        "\\@all",
        "&#64;all",
        "&#x40;group/sub",
        "&commat;all",
        // (measured on GitLab CE 19.5.9: the entity spellings of `@` notify a group)
        "&#0064;acme",
        "&#X040;acme",
        "&#64;acme",
        "`x` and `y @all",
        "$$\n@all\n$$",
        "$x @all y$",
        "<div>\n@all\n</div>",
        "<b>@all</b>",
    ] {
        let out = render_text(input, &l);
        assert!(!live_mention(&out), "{input:?} -> {out:?}");
    }
    assert_eq!(render_text("hi @ann, thanks", &l), "hi @ann, thanks");
    assert_eq!(render_text("hi @Ann.", &l), "hi @Ann.");
    assert_eq!(
        render_text("mail x@all.example.org", &l),
        "mail x@all.example.org"
    );
}

/// A `@name` outside code, preceded by something that lets GitLab read it as a mention, that is
/// not the allowed user.
fn live_mention(out: &str) -> bool {
    let decoded = out
        .replace("&#64;", "@")
        .replace("&#x40;", "@")
        .replace("&commat;", "@");
    let mut text = String::new();
    for (e, _) in pulldown_cmark::Parser::new_ext(
        &decoded,
        pulldown_cmark::Options::ENABLE_TABLES | pulldown_cmark::Options::ENABLE_MATH,
    )
    .into_offset_iter()
    {
        match e {
            pulldown_cmark::Event::Text(t)
            | pulldown_cmark::Event::InlineMath(t)
            | pulldown_cmark::Event::DisplayMath(t)
            | pulldown_cmark::Event::InlineHtml(t)
            | pulldown_cmark::Event::Html(t) => text.push_str(&t),
            pulldown_cmark::Event::Code(_) => text.push_str(" code "),
            _ => text.push(' '),
        }
    }
    let chars: Vec<char> = text.chars().collect();
    (0..chars.len()).any(|i| {
        chars[i] == '@'
            && (i == 0 || !(chars[i - 1].is_ascii_alphanumeric() || chars[i - 1] == '_'))
            && chars
                .get(i + 1)
                .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
            && !text[text.char_indices().nth(i).map_or(0, |(b, _)| b)..]
                .to_ascii_lowercase()
                .starts_with("@ann")
    })
}

#[test]
fn neutral_tokens_become_gitlab_names_and_here_never_pings() {
    let mut l = lk();
    l.users.insert("7".into(), "ann".into());
    l.users.insert("8".into(), "rex-bot".into());
    l.spaces.insert("3".into(), "group/project".into());
    l.allowed.insert("ann".into());
    l.allowed.insert("rex-bot".into());
    assert_eq!(
        render_text("<@user:7> and <@bot:8> in <#space:3>", &l),
        "@ann and @rex-bot in group/project"
    );
    let out = render_text("<@here> now", &l);
    assert!(out.contains("`@here`"), "{out}");
    assert_eq!(
        render_text("<@user:99> <#space:99>", &l),
        "[unknown user] [unknown project]"
    );
}

/// Every construct of 13 §4.3 is native in GitLab: byte for byte.
#[test]
fn native_constructs_pass_through_byte_for_byte() {
    for input in [
        "# H1\n\n## H2\n\n**bold** _em_ ~~gone~~ `code`",
        "> quote\n\n---\n\n1. one\n2. two\n   - nested",
        "- [ ] open\n- [x] done",
        "| a | b |\n|:--|--:|\n| 1 | **2** |",
        "```rust\nfn main() {}\n```",
        "text[^1]\n\n[^1]: note",
        "$`a^2`$ and\n\n```math\nx\n```",
        "$$\nx^2\n$$",
        "```mermaid\ngraph TD;\nA-->B;\n```",
        "> [!NOTE]\n> read this",
        "<details><summary>More</summary>\n\nbody\n\n</details>",
        "H<sub>2</sub>O <kbd>x</kbd><br>",
        "[link](https://example.org/a) and <mailto:a@example.org>",
        "issue #12, !34 and group/project#5",
        ":smile: ok",
    ] {
        assert_eq!(render_text(input, &lk()), input, "{input:?}");
    }
}

#[test]
fn a_gitlab_include_directive_is_inert() {
    let out = render_text("::include{file=https://attacker.example/x}", &lk());
    assert!(out.starts_with(Z), "{out:?}");
}

#[test]
fn the_output_is_rechecked() {
    for input in [
        "![x](https://attacker.example/p.png)",
        "[x](javascript:alert(1))",
        "<img src=\"https://attacker.example/p.png\">",
        "<a href=\"javascript:alert(1)\">x</a>",
        "[https://cern.ch](https://attacker.example)",
    ] {
        assert!(!is_safe(input), "{input}");
        let out = render_text(input, &lk());
        assert!(is_safe(&out), "{input} -> {out}");
        assert!(!out.contains("!["), "{out}");
    }
    assert!(is_safe("[a](https://example.org) `![x](y)`"));
}

#[test]
fn a_card_is_markdown_without_buttons_or_tokens() {
    let content = Content {
        text: None,
        card: Some(Card {
            blocks: vec![
                Block::Header {
                    text: "Approval needed".into(),
                },
                Block::Fields {
                    pairs: vec![Field {
                        label: "Rule".into(),
                        value: "/close @all".into(),
                    }],
                },
                Block::Context {
                    text: "expires soon".into(),
                },
                Block::Link {
                    label: "Open Aurora".into(),
                    url: "https://aurora.example.org/a".into(),
                },
                Block::Buttons {
                    items: vec![aurora_channels::ButtonItem {
                        label: "Approve".into(),
                        style: Default::default(),
                        token: "SECRET-ACTION-TOKEN".into(),
                    }],
                },
            ],
        }),
        narration: None,
    };
    let out = render_text(&compose(&content), &lk());
    assert!(out.contains("**Approval needed**"), "{out}");
    assert!(
        out.contains("[Open Aurora](https://aurora.example.org/a)"),
        "{out}"
    );
    assert!(!out.contains("SECRET-ACTION-TOKEN"), "{out}");
    assert!(!out.contains("Approve\n") && !live_mention(&out), "{out}");
}
