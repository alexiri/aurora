//! docs/27 §Rendering, SEC-178: neutral Markdown → Jira wiki markup. The shared `md2jira`
//! vectors, one fixture per way Jira could run a macro, show an outside image or notify somebody
//! (each live form below was seen live on Jira Software DC 10.3.28 in `renderedBody`), and the
//! output re-check.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeMap;

use aurora_channels::{Block, ButtonItem, ButtonStyle, Card, Content, Field};
use aurora_connector_jira::render::{self, Lookups};
use serde_json::Value;

const ZWSP: char = '\u{200B}';

/// The agent may mention `ann`; `bob` it may not.
fn lk() -> Lookups {
    let mut lk = Lookups::default();
    lk.allowed.insert("ann".into(), "ann".into());
    lk.users.insert("ann".into(), "ann".into());
    lk
}

fn text(neutral: &str) -> String {
    render::render_text(neutral, &lk())
}

fn safe(wiki: &str) -> bool {
    render::is_safe(wiki, &lk().allowed)
}

#[test]
fn the_shared_md2jira_vectors() {
    let file = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/md2jira/vectors.json"
    );
    let vectors: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let cases = vectors["cases"].as_array().unwrap();
    assert!(cases.len() >= 40, "{}", cases.len());
    let mut failed = Vec::new();
    for case in cases {
        let (name, markdown) = (
            case["name"].as_str().unwrap(),
            case["markdown"].as_str().unwrap(),
        );
        let got = render::render_text(markdown, &Lookups::default());
        if got != case["wiki"].as_str().unwrap() {
            failed.push(format!("{name}: {got:?} want {:?}", case["wiki"]));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn every_macro_opener_is_escaped() {
    for (source, want) in [
        ("{html}<b>x</b>{html}", r"\{html\}<b>x</b>\{html\}"),
        ("{include:OPS}", r"\{include:OPS\}"),
        ("{jira:key=OPS-1}", r"\{jira:key=OPS-1\}"),
        (
            "{panel:title=Pay here}x{panel}",
            r"\{panel:title=Pay here\}x\{panel\}",
        ),
        ("{color:red}x{color}", r"\{color:red\}x\{color\}"),
        ("{anchor:top}", r"\{anchor:top\}"),
        ("{quote}", r"\{quote\}"),
        ("{NOFORMAT}", r"\{NOFORMAT\}"),
        ("&#123;color:red&#125;x", r"\{color:red\}x"),
        ("&lbrace;html&rbrace;", r"\{html\}"),
        (r"\{html\}", r"\{html\}"),
        ("<b>{html}</b>", r"<b>\{html\}</b>"),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
}

/// On Jira, `\\` is a line break: `\\{color:red}` runs the macro. A backslash the agent typed
/// never stands next to one the connector wrote.
#[test]
fn a_backslash_never_unescapes_what_follows() {
    for source in [
        r"a \\{color:red}x{color}",
        r"a \\\{color:red}",
        r"`\{color:red}x{color}`",
        r"`\\[~bob]`",
        r"see `a\` {html}",
        r"\\[~bob]",
        r"C:\temp\{html}",
        "x \\\n{html}",
    ] {
        let got = text(source);
        assert!(!got.contains(r"\\"), "{source} → {got:?}");
        assert!(safe(&got), "{source} → {got:?}");
    }
}

/// `{{[~bob]}}` notifies: monospace is no code block on Jira.
#[test]
fn a_code_span_cannot_mention_or_show_an_image() {
    for (source, want) in [
        ("`[~bob]`", r"{{\[\~bob\]}}"),
        (
            "`!http://evil.example/p.png!`",
            r"{{\!http://evil.example/p.png\!}}",
        ),
        ("`a}}[~bob]`", r"{{a\}\}\[\~bob\]}}"),
        ("`@ann`", "{{@ann}}"),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
}

/// A `{code}` block ends at the first `{code}` or `{noformat}` Jira sees, and a block quote at
/// the first `{quote}`, even inside code: none of them can be written inside code.
#[test]
fn fenced_code_cannot_close_its_own_block_or_the_quote_around_it() {
    let got = text("> ```\n> {quote}\n> {noformat}\n> [~bob]\n> {CODE:java}\n> ```");
    assert_eq!(
        got,
        format!(
            "{{quote}}\n{{noformat}}\n{{{ZWSP}quote}}\n{{{ZWSP}noformat}}\n[~bob]\n{{{ZWSP}CODE:java}}\n{{noformat}}\n{{quote}}"
        )
    );
    assert!(safe(&got), "{got:?}");
    // A longer fence keeps a shorter one inside.
    let got = text("````\n```\n{html}\n````");
    assert!(safe(&got), "{got:?}");
    // Indented code is a block too.
    let got = text("    {noformat}\n    [~bob]");
    assert!(got.starts_with("{noformat}\n"), "{got:?}");
    assert!(safe(&got), "{got:?}");
}

#[test]
fn mentions_only_for_allowed_names() {
    for (source, want) in [
        ("hi @ann", "hi [~ann]"),
        ("hi @ANN.", "hi [~ann]."),
        ("(@ann)", "([~ann])"),
        ("**@ann**", "*[~ann]*"),
        ("hi @bob", "hi @bob"),
        ("mail x@ann.example", "mail x@ann.example"),
        // What follows could join the name: nobody can say who would be notified.
        ("@ann&amp;x", "@ann&x"),
        ("@ann\u{200B}ie", "@ann\u{200B}ie"),
        ("@ann*ie*", "@ann_ie_"),
        // The name is read from the rendered text.
        ("@an&#110;", "[~ann]"),
        (r"@ann\_team", "@ann_team"),
        ("@ann&#95;team", "@ann_team"),
        // A typed Jira mention is text.
        ("[~bob]", r"\[~bob\]"),
        ("[~ann]", r"\[~ann\]"),
        ("[the bot|~bob]", r"\[the bot\|~bob\]"),
        // No mention inside a link's label or in code.
        ("[ping @ann](https://e.org)", "[ping @ann|https://e.org]"),
        ("```\n@ann\n```", "{noformat}\n@ann\n{noformat}"),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
}

#[test]
fn neutral_tokens_become_mentions_only_when_known() {
    let mut lk = lk();
    lk.spaces.insert("10000".into(), "OPS".into());
    let got = render::render_text(
        "<@user:ann> and <@bot:ann>, <@user:zed> in <#space:10000> <@here>",
        &lk,
    );
    assert_eq!(got, r"[~ann] and [~ann], \[unknown user\] in OPS @here");
    // Inside code a token is only words.
    let got = render::render_text("`<@user:ann>`", &lk);
    assert_eq!(got, "{{@ann}}");
    let (users, spaces) = render::token_refs("<@user:ann> <@bot:nm> <#space:10000> <@here>");
    assert_eq!(users, ["ann", "nm"]);
    assert_eq!(spaces, ["10000"]);
}

#[test]
fn only_the_names_outside_code_are_looked_up() {
    assert_eq!(
        render::mention_names("@Ann and @bob, `@carol`\n```\n@dave\n```\n@ann x@erin.org"),
        ["ann", "bob"]
    );
}

/// (FIX-335) A link whose text is a GitLab short reference stays a link: the `!` is escaped in
/// the label (so it is no image) and the address is the target.
#[test]
fn a_link_labelled_with_a_short_reference_stays_a_link() {
    const URL: &str = "https://gitlab.example.org/grp/proj/-/merge_requests/91";
    for (label, written) in [
        ("!91", r"\!91"),
        ("grp/proj!91", r"grp/proj\!91"),
        ("#12", "#12"),
    ] {
        let source = format!("See [{label}]({URL}).");
        let got = text(&source);
        assert_eq!(got, format!("See [{written}|{URL}]."), "{source}");
        assert!(safe(&got), "{got}");
    }
}

#[test]
fn links_follow_the_rules() {
    for (source, want) in [
        ("[docs](https://e.org/x)", "[docs|https://e.org/x]"),
        ("<https://e.org/a>", "https://e.org/a"),
        ("[mail](mailto:a@e.org)", "[mail|mailto:a@e.org]"),
        ("[x](ftp://e.org/f)", "x (ftp://e.org/f)"),
        ("[x](/secure/admin)", "x (/secure/admin)"),
        ("[x](#top)", "x (#top)"),
        ("[f](^secret.txt)", r"f (^secret.txt)"),
        ("[u](~ann)", "u (~ann)"),
        // The label names another host than the link goes to.
        (
            "[bank.example](https://evil.example)",
            r"[bank.example|https://evil.example] (→ evil.example)",
        ),
        (
            "[bank.example](https://evil.example) (→ evil.example)",
            r"[bank.example|https://evil.example] (→ evil.example)",
        ),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
    let got = text("[a]b](https://e.org/]x[|y)");
    assert!(safe(&got), "{got}");
}

/// A `[label|address]` is written as the Markdown link would be, host suffix included.
#[test]
fn a_jira_style_link_follows_the_link_rules() {
    for (source, want) in [
        (
            "[example.org|https://evil.test]",
            "[example.org|https://evil.test] (→ evil.test)",
        ),
        ("[mail|mailto:a@e.org]", "[mail|mailto:a@e.org]"),
        (
            "[a|https://e.org/__init__/*x*_(y)]",
            "[a|https://e.org/__init__/*x*_(y)]",
        ),
        (
            "[<@user:nobody>|https://e.org]",
            r"[\[unknown user\]|https://e.org]",
        ),
        ("[@ann|https://e.org]", "[@ann|https://e.org]"),
        (
            "- [a|https://e.org]\n\n> [b|https://e.org]",
            "* [a|https://e.org]\n\nbq. [b|https://e.org]",
        ),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
}

/// An autolink in the label would make a link of a link, so the form stays text. A code span
/// in the label does not; and an address without `//` is whatever its Markdown link is.
#[test]
fn a_jira_style_label_holds_no_link() {
    assert_eq!(
        text("[<https://f.org>|https://e.org]"),
        text(r"\[<https://f.org>\|https://e.org\]")
    );
    assert_eq!(text("[`x`|https://e.org]"), "[{{x}}|https://e.org]");
    assert_eq!(text("[a|https:evil.test]"), text("[a](https:evil.test)"));
}

/// Every other bracket form stays text: no link and no mention comes out of it.
#[test]
fn other_bracket_forms_are_not_links() {
    const TEXT: &str = r"\[a\|https://e.org\]";
    const CODE: &str = "{noformat}\n[a|https://e.org]\n{noformat}";
    for (source, want) in [
        ("[~stranger]", r"\[~stranger\]"),
        ("[a|~stranger]", r"\[a\|~stranger\]"),
        ("[~a|https://e.org]", r"\[~a\|https://e.org\]"),
        (r"[\~a|https://e.org]", r"\[~a\|https://e.org\]"),
        ("[ |https://e.org]", r"\[ \|https://e.org\]"),
        ("[a|ABC-1]", r"\[a\|ABC-1\]"),
        ("[a|ftp://e.org]", r"\[a\|ftp://e.org\]"),
        ("[a|file:///etc/passwd]", r"\[a\|file:///etc/passwd\]"),
        ("[a|https://e.org|b]", r"\[a\|https://e.org%7Cb\]"),
        ("[a|b|https://e.org]", r"\[a\|b\|https://e.org\]"),
        ("[a|https://e.org x]", r"\[a\|https://e.org x\]"),
        (r"[a\|https://e.org]", TEXT),
        (r"[a|https://e.org\]", TEXT),
        ("&#91;a|https://e.org]", TEXT),
        ("[a&#124;https://e.org]", TEXT),
        ("[a|https://e.org&#93;", TEXT),
        ("![a|https://e.org]", r"\!\[a\|https://e.org\]"),
        ("    [a|https://e.org]", CODE),
        ("```\n[a|https://e.org]\n```", CODE),
        (
            "| [a\\|https://e.org] |\n|---|",
            r"||\[a\|https://e.org\]||",
        ),
        (
            "<div>\n[a|https://e.org]\n</div>",
            "<div>\n\\[a\\|https://e.org\\]\n</div>",
        ),
        (
            "[[a|https://e.org]](https://f.org)",
            r"[\[a¦https://e.org\]|https://f.org]",
        ),
        (
            "[a|https://e.org](https://f.org)",
            "[a¦https://e.org|https://f.org]",
        ),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
}

/// Jira may split a link at an escaped `\|` too, and what follows would be its target: a
/// label never holds a `|`, so `[a|~stranger](…)` cannot become a mention.
#[test]
fn a_link_label_never_holds_a_pipe() {
    for (source, want) in [
        (
            "[a|~stranger](https://e.org)",
            "[a¦~stranger|https://e.org]",
        ),
        (
            r"[a\|~stranger](https://e.org)",
            "[a¦~stranger|https://e.org]",
        ),
        (
            "[a&#124;~stranger](https://e.org)",
            "[a¦~stranger|https://e.org]",
        ),
        (
            "[`a|~stranger`](https://e.org)",
            r"[{{a¦\~stranger}}|https://e.org]",
        ),
        (
            "| [x\\|y](https://e.org) |\n|---|",
            "||[x¦y|https://e.org]||",
        ),
    ] {
        let got = text(source);
        assert_eq!(got, want, "{source}");
        assert!(safe(&got), "{got}");
    }
    for live in [
        r"[a\|~stranger|https://e.org]",
        r"[a\|b|https://e.org]",
        "[{{a|~stranger}}|https://e.org]",
    ] {
        assert!(!safe(live), "{live:?} passed the re-check");
    }
}

#[test]
fn no_image_is_ever_written() {
    for source in [
        "![a](https://evil.example/p.png)",
        "!https://evil.example/p.png!",
        "!attached.png|thumbnail!",
        "https://e.org/!x! !y.png!",
        "<img src=\"https://evil.example/p.png\">",
        "&#33;https://evil.example/p.png&#33;",
        "| !a.png! |\n|---|\n| ![b](c) |",
        "# !a.png!",
    ] {
        let got = text(source);
        assert!(safe(&got), "{source} → {got:?}");
    }
}

/// The re-check is the last guard: every form Jira rendered live is refused, whatever wrote it.
#[test]
fn the_recheck_refuses_every_live_form() {
    for live in [
        "[~bob]",
        "[~BOB]",
        "[the bot|~bob]",
        "{{[~bob]}}",
        "||[~bob]||",
        "bq. [~bob]",
        "{color:red}x{color}",
        "{html}<script>1</script>{html}",
        "{include:OPS}",
        "{panel:title=x}y{panel}",
        r"a \\{color:red}x",
        r"a \\[~bob]",
        "{quote}\n{noformat}\n{quote}\n[~bob]\n{noformat}\n{quote}",
        "{noformat}\n{noformat} [~bob]\n{noformat}",
        "{noformat}\nunclosed",
        "{code:java}\nx\n{noformat}\n[~bob]\n{code}",
        "{code:brainfuck}\nx\n{code}",
        "!http://evil.example/p.png!",
        "!attached.png|thumbnail!",
        "[^secret.txt]",
        "[x|javascript:alert(1)]",
        "[x|http://a.example|tip]",
        "[OPS-1]",
        "{{a",
        "a }} b",
        "[open",
        "{anchor:x}",
    ] {
        assert!(!safe(live), "{live:?} passed the re-check");
    }
    // What the connector does write passes.
    for fine in [
        "[~ann]",
        "[label|https://e.org/a]",
        "[https://e.org]",
        r"\[~bob\] \{html\} \!a.png!",
        "{{x \\{y\\}}}",
        "{quote}\n{noformat}\n[~bob] {color:red}\n{noformat}\n{quote}",
        "{code:python}\nx = {1}\n{code}",
        "a! b",
        "||a||b||\n|1|x\\|y|",
        "[{{x}} y|https://e.org]",
    ] {
        assert!(safe(fine), "{fine:?} was refused");
    }
}

#[test]
fn the_plain_text_fallback_keeps_nothing_live() {
    for source in [
        "{color:red}[~bob] !a.png! {{x}} @ann",
        r"a \\{html} \[~bob\]",
        "[x|https://e.org] {noformat}",
        "<@user:ann> <@here>",
    ] {
        let got = render::plain(source);
        assert!(
            render::is_safe(&got, &BTreeMap::new()),
            "{source} → {got:?}"
        );
    }
}

/// Dangerous fragments in every pairing and triple, inside and outside markup blocks: nothing
/// the converter writes fails the re-check, so the plain-text fallback is never the answer.
#[test]
fn no_combination_of_dangerous_fragments_gets_through() {
    const PIECES: [&str; 22] = [
        "{",
        "}",
        "[",
        "]",
        "~bob",
        "!",
        "|",
        "\\",
        "`",
        "```\n",
        "> ",
        "- ",
        "# ",
        "{quote}",
        "{noformat}",
        "{code}",
        "{{",
        "}}",
        "@ann",
        "https://e.org/",
        "\n",
        " ",
    ];
    let mut checked = 0;
    for a in PIECES {
        for b in PIECES {
            for c in PIECES {
                let source = format!("{a}{b}~bob{c}x.png! {a}{c}");
                let got = render::convert(&source, &lk());
                assert!(safe(&got), "{source:?} → {got:?}");
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 22 * 22 * 22);
}

#[test]
fn a_card_is_text_with_a_dashboard_link_and_no_buttons() {
    let content = Content {
        text: None,
        card: Some(Card {
            blocks: vec![
                Block::Header {
                    text: "Approval needed".into(),
                },
                Block::Fields {
                    pairs: vec![Field {
                        label: "Agent".into(),
                        value: "Rex".into(),
                    }],
                },
                Block::Link {
                    label: "Open [dashboard]".into(),
                    url: "https://aurora.example/a".into(),
                },
                Block::Buttons {
                    items: vec![ButtonItem {
                        label: "Approve".into(),
                        style: ButtonStyle::Primary,
                        token: "v2.secret".into(),
                    }],
                },
            ],
        }),
        narration: None,
    };
    let got = render::render_text(&render::compose(&content), &Lookups::default());
    assert_eq!(
        got,
        "*Approval needed*\n\n* *Agent:* Rex\n\n[Open \\[dashboard\\]|https://aurora.example/a]"
    );
    assert!(!got.contains("v2.secret"));
}
