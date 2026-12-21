use ratatui::{
    style::Style,
    text::{Line, Span, Text},
};

/// Visible width in terminal cells, measured by ratatui itself.
pub fn line_width(line: &Line) -> u16 {
    line.width() as u16
}

/// Widest row in `lines`; 0 when empty.
pub fn max_line_width(lines: &[Line]) -> u16 {
    lines.iter().map(line_width).max().unwrap_or(0)
}

/// Pads `line` with trailing spaces until it fills `width` cells.
///
/// Every row of a bubble must overwrite all of its cells, otherwise a short
/// row leaves stale glyphs from previous frames behind.
pub fn pad_line_to_width(line: &mut Line<'static>, width: u16) {
    let missing = width.saturating_sub(line_width(line));
    if missing > 0 {
        line.spans.push(Span::raw(" ".repeat(missing as usize)));
    }
}

/// Horizontal rule exactly `width` cells wide (`─` is one cell).
pub fn divider_line(width: u16, style: Style) -> Line<'static> {
    Line::from(Span::styled("─".repeat(width as usize), style))
}

/// Splits one logical `line` into rows that each fit `max_width` cells.
///
/// Words are whitespace-separated and are never split. A lone word wider
/// than `max_width` overflows on its own row.
pub fn wrap_line(line: &Line<'static>, max_width: u16) -> Vec<Line<'static>> {
    let max = max_width as usize;
    let words = split_line_into_words(line);
    if words.is_empty() {
        return vec![fresh_row(line)];
    }
    let mut rows = Vec::new();
    let mut current = fresh_row(line);
    let mut current_width = 0_usize;
    for word in words {
        let word_width: usize = word.iter().map(|span| span.width()).sum();
        if current_width > 0 {
            if current_width + 1 + word_width > max {
                rows.push(current);
                current = fresh_row(line);
                current_width = 0;
            } else {
                current.spans.push(Span::raw(" "));
                current_width += 1;
            }
        }
        for span in word {
            current_width += span.width();
            current.spans.push(span);
        }
    }
    rows.push(current);
    rows
}

/// Wraps every logical line of `text` into rows fitting `max_width` cells.
pub fn wrap_text(text: &Text<'static>, max_width: u16) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    for line in &text.lines {
        rows.extend(wrap_line(line, max_width));
    }
    if rows.is_empty() {
        rows.push(Line::default());
    }
    rows
}

/// Shortens `line` to at most `max_width` cells, keeping span styles.
pub fn truncate_line(
    line: &Line<'static>,
    max_width: u16,
    suffix: Option<&str>,
) -> Line<'static> {
    let max = max_width as usize;
    if line_width(line) as usize <= max {
        return line.clone();
    }
    let mut suffix = suffix.unwrap_or("").to_owned();
    let mut suffix_width = Line::from(suffix.clone()).width();
    if suffix_width > max {
        if max >= 1 {
            suffix = "…".to_owned();
        } else {
            suffix = String::new();
        }
        suffix_width = Line::from(suffix.clone()).width();
    }
    let budget = max.saturating_sub(suffix_width);
    let mut kept = fresh_row(line);
    let mut kept_width = 0_usize;
    for span in &line.spans {
        let mut fragment = String::new();
        let mut fragment_width = 0_usize;
        for ch in span.content.chars() {
            let char_width = Span::raw(ch.to_string()).width();
            if kept_width + fragment_width + char_width > budget {
                if !fragment.is_empty() {
                    kept.spans.push(Span::styled(fragment, span.style));
                }
                kept.spans.push(Span::raw(suffix.clone()));
                return kept;
            }
            fragment.push(ch);
            fragment_width += char_width;
        }
        if !fragment.is_empty() {
            kept_width += fragment_width;
            kept.spans.push(Span::styled(fragment, span.style));
        }
        if kept_width >= budget {
            break;
        }
    }
    kept.spans.push(Span::raw(suffix));
    kept
}

/// A word is a run of non-whitespace fragments; each fragment keeps the
/// style of the span it came from.
fn split_line_into_words(line: &Line<'static>) -> Vec<Vec<Span<'static>>> {
    let mut words: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current_word: Vec<Span<'static>> = Vec::new();
    for span in &line.spans {
        let mut fragment = String::new();
        for ch in span.content.chars() {
            if ch.is_whitespace() {
                if !fragment.is_empty() {
                    current_word.push(Span::styled(
                        std::mem::take(&mut fragment),
                        span.style,
                    ));
                }
                if !current_word.is_empty() {
                    words.push(std::mem::take(&mut current_word));
                }
            } else {
                fragment.push(ch);
            }
        }
        if !fragment.is_empty() {
            current_word.push(Span::styled(fragment, span.style));
        }
    }
    if !current_word.is_empty() {
        words.push(current_word);
    }
    words
}

/// Empty row inheriting the logical line's style/alignment.
fn fresh_row(line: &Line<'static>) -> Line<'static> {
    let mut row = Line::default();
    row.style = line.style;
    row.alignment = line.alignment;
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::Color;

    fn rendered(text: &Text<'static>, max_width: u16) -> Vec<String> {
        wrap_text(text, max_width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn wraps_greedily_and_preserves_newlines() {
        assert_eq!(
            rendered(&Text::from("hello world foo"), 10),
            vec!["hello", "world foo"]
        );
        assert_eq!(rendered(&Text::from("a  b\n\nc"), 10), vec!["a b", "", "c"]);
    }

    #[test]
    fn wrap_line_preserves_span_styles() {
        let line = Line::from(vec![
            Span::styled("hello", Style::new().fg(Color::Red)),
            Span::raw(" world foo"),
        ]);
        let rows = wrap_line(&line, 10);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].to_string(), "hello");
        assert_eq!(rows[0].spans[0].style.fg, Some(Color::Red));
        assert_eq!(rows[1].to_string(), "world foo");
    }

    #[test]
    fn truncate_line_stays_within_width_and_keeps_style() {
        let line = Line::from(vec![
            Span::styled("hello world", Style::new().fg(Color::Red)),
            Span::raw(" goodbye"),
        ]);
        let narrowed = truncate_line(&line, 8, Some("…"));
        assert!(narrowed.width() <= 8);
        assert!(narrowed.to_string().ends_with('…'));
        assert_eq!(narrowed.spans[0].style.fg, Some(Color::Red));
    }

    #[test]
    fn overlong_words_overflow_on_their_own_line() {
        assert_eq!(
            rendered(&Text::from("supercalifragilistic"), 10),
            vec!["supercalifragilistic"]
        );
    }
}
