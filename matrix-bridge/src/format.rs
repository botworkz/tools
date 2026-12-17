//! Markdown to the HTML Matrix clients show, and the plain text beside it.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use fancy_regex::{Captures, Regex};

/// Words that address everyone in a room, not an account.
pub const BROADCAST: [&str; 5] = ["all", "everyone", "room", "here", "channel"];

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a pattern that is written here")
}

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| re($pattern));
    };
}

pattern!(CODE, r"`[^`]+`");
pattern!(NAMED_LINK, r"\[([^\]]+)\]\((https?://[^)\s]+)\)");
// A link ends at a quote: it is put into an attribute.
pattern!(BARE_LINK, r#"(?<!["=])(https?://[^\s<"]+[^\s<".,;:!?)\]])"#);
pattern!(STRONG, r"\*\*(.+?)\*\*");
pattern!(EM_STAR, r"(?<![\w*])\*(?!\s)(.+?)(?<!\s)\*(?![\w*])");
pattern!(EM_UNDERSCORE, r"(?<!\w)_(?!\s)(.+?)(?<!\s)_(?!\w)");
pattern!(DEL, r"~~(.+?)~~");
pattern!(KEPT, r"\x00(\d+)\x00");
pattern!(HEADING, r"^(#{1,6})\s+(.*)");
pattern!(TABLE_RULE, r"^\s*\|?\s*:?-{2,}");
pattern!(ITEM, r"^\s*([-*+]|\d+[.)])\s+(.*)");
pattern!(LOCALHOST, r"\bhttps?://((?:[\w-]+\.)*localhost(?::\d+)?)");
// A name after an `@`, but not the start of a full id (`@name:server`).
pattern!(
    AT_NAME,
    r"(?<![\w@/])@(?![a-z0-9._=/+-]+:[\w\[])([a-z][a-z0-9_-]*)\b"
);

/// A pattern can give up on a text (it tries only so many ways to match it).
/// That is an error of the text, and never the end of the program: whoever
/// asks falls back on the text as it is.
type Tried<T> = Result<T, Box<fancy_regex::Error>>;

fn sub(pattern: &Regex, text: &str, with: impl Fn(&Captures<str>) -> String) -> Tried<String> {
    let done = pattern.try_replacen(text, 0, |c: &Captures<str>| with(c))?;
    Ok(done.into_owned())
}

fn wrap(pattern: &Regex, text: &str, tag: &str) -> Tried<String> {
    sub(pattern, text, |c| format!("<{tag}>{}</{tag}>", &c[1]))
}

pub fn escape(text: &str, quotes: bool) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if quotes => out.push_str("&quot;"),
            '\'' if quotes => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
    out
}

/// Inline markdown on one line of text: code, links, bold, italic. A line
/// the patterns give up on is shown as the text it is.
fn inline(text: &str) -> String {
    marked(text).unwrap_or_else(|_| escape(text, false))
}

fn marked(text: &str) -> Tried<String> {
    let mut parts = Vec::new();
    let mut last = 0;
    for m in CODE.find_iter(text) {
        let m = m?;
        parts.push(&text[last..m.start()]);
        parts.push(m.as_str());
        last = m.end();
    }
    parts.push(&text[last..]);
    let mut out = String::new();
    for part in parts {
        if part.len() > 1 && part.starts_with('`') && part.ends_with('`') {
            out.push_str("<code>");
            out.push_str(&escape(&part[1..part.len() - 1], true));
            out.push_str("</code>");
            continue;
        }
        // A named link is set aside while the rest is escaped and marked up.
        let links = std::cell::RefCell::new(Vec::new());
        let h = sub(&NAMED_LINK, part, |c| {
            let mut links = links.borrow_mut();
            links.push(format!(
                "<a href=\"{}\">{}</a>",
                escape(&c[2], true),
                escape(&c[1], true)
            ));
            format!("\x00{}\x00", links.len() - 1)
        })?;
        let h = escape(&h, false);
        // The text is escaped but for its quotes, of which a link has no
        // double one: the single ones are escaped for the attribute.
        let h = sub(&BARE_LINK, &h, |c| {
            format!("<a href=\"{0}\">{0}</a>", c[1].replace('\'', "&#x27;"))
        })?;
        let h = wrap(&STRONG, &h, "strong")?;
        let h = wrap(&EM_STAR, &h, "em")?;
        let h = wrap(&EM_UNDERSCORE, &h, "em")?;
        let h = wrap(&DEL, &h, "del")?;
        let links = links.into_inner();
        let h = sub(&KEPT, &h, |c| {
            c[1].parse::<usize>()
                .ok()
                .and_then(|n| links.get(n).cloned())
                .unwrap_or_default()
        })?;
        out.push_str(&h);
    }
    Ok(out)
}

fn cells(row: &str) -> Vec<&str> {
    row.trim()
        .trim_matches('|')
        .split('|')
        .map(str::trim)
        .collect()
}

fn item(line: &str) -> Option<(bool, &str)> {
    let c = ITEM.captures(line).ok()??;
    let ordered = !matches!(c.get(1)?.as_str(), "-" | "*" | "+");
    Some((ordered, c.get(2)?.as_str()))
}

/// Markdown to Matrix HTML: code blocks, headings, lists, tables, quotes.
pub fn to_html(text: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    let mut out: Vec<String> = Vec::new();
    let mut para: Vec<&str> = Vec::new();
    let mut i = 0;

    fn flush(out: &mut Vec<String>, para: &mut Vec<&str>) {
        if !para.is_empty() {
            let lines: Vec<String> = para.iter().map(|p| inline(p)).collect();
            out.push(format!("<p>{}</p>", lines.join("<br>")));
            para.clear();
        }
    }
    let is_match = |pattern: &Regex, line: &str| pattern.is_match(line).unwrap_or(false);

    while i < lines.len() {
        let line = lines[i];
        if let Some(lang) = line.strip_prefix("```") {
            flush(&mut out, &mut para);
            let lang = lang.trim();
            let mut code = Vec::new();
            i += 1;
            while i < lines.len() && !lines[i].starts_with("```") {
                code.push(lines[i]);
                i += 1;
            }
            let class = if lang.is_empty() {
                String::new()
            } else {
                format!(" class=\"language-{}\"", escape(lang, true))
            };
            out.push(format!(
                "<pre><code{class}>{}</code></pre>",
                escape(&code.join("\n"), true)
            ));
            i += 1;
            continue;
        }
        if let Ok(Some(c)) = HEADING.captures(line) {
            flush(&mut out, &mut para);
            let n = c[1].len();
            out.push(format!("<h{n}>{}</h{n}>", inline(&c[2])));
            i += 1;
            continue;
        }
        if line.trim_start().starts_with('|')
            && i + 1 < lines.len()
            && is_match(&TABLE_RULE, lines[i + 1])
        {
            flush(&mut out, &mut para);
            let mut table = String::from("<table><thead><tr>");
            for cell in cells(line) {
                table.push_str(&format!("<th>{}</th>", inline(cell)));
            }
            table.push_str("</tr></thead><tbody>");
            i += 2;
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                table.push_str("<tr>");
                for cell in cells(lines[i]) {
                    table.push_str(&format!("<td>{}</td>", inline(cell)));
                }
                table.push_str("</tr>");
                i += 1;
            }
            out.push(table + "</tbody></table>");
            continue;
        }
        if let Some((ordered, _)) = item(line) {
            flush(&mut out, &mut para);
            let mut items: Vec<String> = Vec::new();
            while i < lines.len() {
                if let Some((_, text)) = item(lines[i]) {
                    items.push(text.to_string());
                } else if (lines[i].starts_with("  ") || lines[i].starts_with('\t'))
                    && !lines[i].trim().is_empty()
                    && !items.is_empty()
                {
                    let last = items.last_mut().expect("it has an item");
                    last.push(' ');
                    last.push_str(lines[i].trim());
                } else {
                    break;
                }
                i += 1;
            }
            let tag = if ordered { "ol" } else { "ul" };
            let items: String = items
                .iter()
                .map(|x| format!("<li>{}</li>", inline(x)))
                .collect();
            out.push(format!("<{tag}>{items}</{tag}>"));
            continue;
        }
        if line.starts_with('>') {
            flush(&mut out, &mut para);
            let mut quote = Vec::new();
            while i < lines.len() && lines[i].starts_with('>') {
                quote.push(inline(lines[i][1..].trim_start()));
                i += 1;
            }
            out.push(format!("<blockquote>{}</blockquote>", quote.join("<br>")));
            continue;
        }
        if line.trim().is_empty() {
            flush(&mut out, &mut para);
        } else {
            para.push(line);
        }
        i += 1;
    }
    flush(&mut out, &mut para);
    if out.len() == 1 && out[0].starts_with("<p>") {
        return out[0][3..out[0].len() - 4].to_string();
    }
    out.concat()
}

/// The plain body of a message. It keeps a named link's text but not its
/// URL, so clients don't fetch a preview for every link; the HTML carries the
/// link. A server can't preview pages on localhost (they're the reader's, not
/// its own), so the scheme is dropped there: no empty preview card.
pub fn plain(text: &str) -> String {
    sub(&NAMED_LINK, text, |c| c[1].to_string())
        .and_then(|body| sub(&LOCALHOST, &body, |c| c[1].to_string()))
        .unwrap_or_else(|_| text.to_string())
}

/// The names a text addresses with `@name`.
pub fn at_names(text: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for found in AT_NAME.captures_iter(text) {
        // A text the pattern gives up on names nobody further.
        let Ok(found) = found else { break };
        if !BROADCAST.contains(&&found[1]) {
            names.insert(found[1].to_string());
        }
    }
    names
}

/// Whether a text has `name` in it as a word: `@name` only, or bare as well.
pub fn names(text: &str, name: &str, bare: bool) -> bool {
    let at = if bare { "@?" } else { "@" };
    let pattern = format!(r"(?i)(^|[^\w-]){at}{}([^\w-]|$)", fancy_regex::escape(name));
    Regex::new(&pattern)
        .and_then(|p| p.is_match(text))
        .unwrap_or(false)
}

/// Whether a text addresses everyone, with `@room`, `@here` and the like.
pub fn broadcast(text: &str) -> bool {
    static PATTERN: LazyLock<Regex> =
        LazyLock::new(|| re(&format!(r"(?i)(^|\s)@({})\b", BROADCAST.join("|"))));
    PATTERN.is_match(text).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Markdown and the Matrix HTML it should become: `tests/format-cases.json`.
    #[test]
    fn the_format_cases() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../tests/format-cases.json")).unwrap();
        assert!(cases.len() > 20);
        for case in cases {
            let text = case["text"].as_str().unwrap();
            assert_eq!(
                to_html(text),
                case["html"].as_str().unwrap(),
                "html of {text:?}"
            );
            assert_eq!(
                plain(text),
                case["body"].as_str().unwrap(),
                "body of {text:?}"
            );
            let named: Vec<String> = at_names(text).into_iter().collect();
            let wanted: Vec<String> = serde_json::from_value(case["names"].clone()).unwrap();
            assert_eq!(named, wanted, "names in {text:?}");
        }
    }

    #[test]
    fn names_before_a_colon() {
        let named = |text: &str| at_names(text).into_iter().collect::<Vec<_>>();
        assert_eq!(named("@name: hello"), ["name"]);
        assert_eq!(named("@name:"), ["name"]);
        assert_eq!(named("@name:server"), [] as [&str; 0]);
        assert_eq!(named("@name:server.tld: hello"), [] as [&str; 0]);
        assert_eq!(named("@name-two:server.tld and @other: yes"), ["other"]);
        assert_eq!(named("@name:[::1]:8448"), [] as [&str; 0]);
        assert_eq!(named("@room: hello, @name, (@other)"), ["name", "other"]);
    }

    #[test]
    fn who_is_named() {
        assert!(names("hello tester", "tester", true));
        assert!(!names("hello tester", "tester", false));
        assert!(names("hello @Tester, there", "tester", false));
        assert!(!names("tester-two", "tester", true));
        assert!(!names("contester", "tester", true));
        assert!(broadcast("so @here it is"));
        assert!(!broadcast("x@here"));
    }

    #[test]
    fn a_link_can_not_add_to_its_tag() {
        let html = to_html(r#"see https://x.example/"onmouseover="alert(1) now"#);
        assert_eq!(
            html,
            r#"see <a href="https://x.example/">https://x.example/</a>"onmouseover="alert(1) now"#
        );
        let html = to_html("see https://x.example/it's and 'https://y.example/a'b");
        assert!(
            !html[html.find("href").unwrap()..]
                .split('>')
                .next()
                .unwrap()
                .contains('\''),
            "{html}"
        );
        assert!(
            html.contains(
                r#"<a href="https://x.example/it&#x27;s">https://x.example/it&#x27;s</a>"#
            ),
            "{html}"
        );
        let html = to_html(r#"[a "b"](https://x.example/"c'd)"#);
        assert_eq!(
            html,
            r#"<a href="https://x.example/&quot;c&#x27;d">a &quot;b&quot;</a>"#
        );
    }

    #[test]
    fn texts_a_pattern_gives_up_on() {
        // Each of these is more than the patterns try: they used to end the task.
        for text in [
            "*.rs ".repeat(1500),
            " _x".repeat(3000),
            format!("**a** {} https://x.example/y", "*".repeat(4000)),
        ] {
            let html = to_html(&text);
            assert!(!html.is_empty());
            assert_eq!(plain(&text), text);
            at_names(&text);
            names(&text, "me", true);
            broadcast(&text);
        }
        let hard = "*.rs ".repeat(1500);
        assert!(wrap(&EM_STAR, &hard, "em").is_err());
        // The line is then as it was written, and the others are marked up.
        let html = to_html(&format!("**bold**\n{hard}"));
        assert!(
            html.starts_with("<strong>bold</strong><br>*.rs *.rs "),
            "{}",
            &html[..60]
        );
    }
}
