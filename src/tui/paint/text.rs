//! Word wrap for task lines and dialog bodies: indentation-preserving, and
//! splitting over-long tokens on rendered-cluster boundaries so a multi-code
//! point glyph is never cut in half.

use super::display_width;

pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    if width == 0 {
        return out;
    }
    for raw in text.lines() {
        // `replace` allocates a fresh String even when there is no tab to
        // expand, which is the common case for task lines.
        let expanded = if raw.contains('\t') {
            std::borrow::Cow::Owned(raw.replace('\t', "    "))
        } else {
            std::borrow::Cow::Borrowed(raw)
        };
        if expanded.trim_end().is_empty() {
            out.push(String::new());
            continue;
        }
        // Preserve indentation: tasks often contain code blocks and lists.
        // Measure in characters, not bytes: a U+3000 or a no-break space is
        // several bytes but one character, and slicing by the byte offset
        // swallowed the first words of the line.
        let trimmed = expanded.trim_start();
        let indent_len = expanded.chars().count() - trimmed.chars().count();
        let indent: String = expanded
            .chars()
            .take(indent_len.min(width.saturating_sub(1)))
            .collect();
        let indent_w = display_width(&indent);
        let body = trimmed.trim_end();
        let mut line = indent.clone();
        let mut used = indent_w;
        for word in body.split_whitespace() {
            let w = display_width(word);
            if used > indent_w && used + 1 + w > width {
                out.push(std::mem::take(&mut line));
                line.push_str(&indent);
                used = indent_w;
            }
            if used > indent_w {
                line.push(' ');
                used += 1;
            }
            if w > width.saturating_sub(indent_w).max(1) {
                // Break very long tokens on rendered-cluster boundaries, so a
                // variation selector, a ZWJ join or a flag pair is never split
                // across rows - a split cluster draws columns its code points
                // do not predict, which overflows the row.
                let mut rest = word;
                while !rest.is_empty() {
                    let budget = width.saturating_sub(used).max(1);
                    let (mut cut, mut cut_w) =
                        crate::util::boundary_at_with_width(rest, budget);
                    if cut == 0 {
                        if used > indent_w {
                            out.push(std::mem::take(&mut line));
                            line.push_str(&indent);
                            used = indent_w;
                            continue;
                        }
                        // A single cluster wider than the whole row: keep it
                        // intact and let the row clip it.
                        cut = crate::util::cluster_len(rest);
                        cut_w = display_width(&rest[..cut]);
                    }
                    line.push_str(&rest[..cut]);
                    used += cut_w;
                    rest = &rest[cut..];
                    if !rest.is_empty() {
                        out.push(std::mem::take(&mut line));
                        line.push_str(&indent);
                        used = indent_w;
                    }
                }
            } else {
                line.push_str(word);
                used += w;
            }
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_multibyte_indent_keeps_every_word() {
        // U+3000 is three bytes and one character: measuring the indent in
        // bytes made `wrap` treat the first two characters of the body as
        // indentation and glue the words together.
        assert_eq!(wrap("\u{3000}ab cd", 40), vec!["\u{3000}ab cd".to_string()]);
    }

    #[test]
    fn an_ascii_indent_is_preserved() {
        assert_eq!(wrap("    one two", 40), vec!["    one two".to_string()]);
    }

    #[test]
    fn a_long_indent_does_not_hide_the_body() {
        // A body token wider than the room left after the indent is split
        // across rows, but no character may go missing.
        let wrapped = wrap("        deep", 6);
        let joined: String = wrapped
            .join("")
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(joined.ends_with("deep"), "{wrapped:?}");
    }
}