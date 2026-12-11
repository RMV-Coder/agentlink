//! Post text as HTML for the chat page: everything escaped, then a small
//! Markdown subset (code blocks, inline code, bold, italic, line breaks).
//! Links stay text; no other HTML is ever produced.

fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Wrap each paired `mark`…`mark` span in `tag`, rendering the inside with
/// `inside` and the rest with `outside`. An unpaired or empty pair stays text.
fn pairs(
    s: &str,
    mark: &str,
    tag: &str,
    outside: &dyn Fn(&str) -> String,
    inside: &dyn Fn(&str) -> String,
) -> String {
    let parts: Vec<&str> = s.split(mark).collect();
    let mut out = String::new();
    for (i, p) in parts.iter().enumerate() {
        let closed = i + 1 < parts.len();
        if i % 2 == 0 {
            out.push_str(&outside(p));
        } else if closed && !p.is_empty() {
            out.push_str(&format!("<{tag}>{}</{tag}>", inside(p)));
        } else {
            out.push_str(mark);
            out.push_str(&outside(p));
            if closed {
                out.push_str(mark);
            }
        }
    }
    out
}

fn br(s: &str) -> String {
    s.replace('\n', "<br>")
}

fn italic(s: &str) -> String {
    pairs(s, "*", "em", &br, &br)
}

fn emphasis(s: &str) -> String {
    pairs(s, "**", "strong", &italic, &italic)
}

/// Text outside code blocks: inline code (kept as is), emphasis elsewhere.
fn inline(s: &str) -> String {
    pairs(s, "`", "code", &emphasis, &|x: &str| x.to_string())
}

/// A post body as safe HTML.
pub fn post_html(body: &str) -> String {
    let text = escape(&body.replace("\r\n", "\n"));
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(start) = rest.find("```") {
        let before = &rest[..start];
        out.push_str(&inline(before.strip_suffix('\n').unwrap_or(before)));
        let after = &rest[start + 3..];
        // The opening fence's line (a language name) is not code.
        let code_start = after.find('\n').map_or(after.len(), |n| n + 1);
        let code = &after[code_start..];
        let (code, next) = match code.find("```") {
            Some(end) => (&code[..end], &code[end + 3..]),
            None => (code, ""),
        };
        out.push_str(&format!("<pre><code>{code}</code></pre>"));
        rest = next.strip_prefix('\n').unwrap_or(next);
    }
    out.push_str(&inline(rest));
    out
}
