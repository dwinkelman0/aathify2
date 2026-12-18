use ratatui::{
    style::Style,
    text::{Line, Span, Text},
};

/// Visible width measured in terminal cells.
///
/// Central authority for width: every layout measurement in `chat/` must go
/// through `DisplayWidth` (or the free helpers below, which delegate to it).
/// Never use `str::len` (bytes) or `chars().count()` (code points) for
/// layout: both overcount combining marks such as Tamil vowel signs, which
/// `Line::width` correctly counts as zero width.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DisplayWidth(u16);

impl DisplayWidth {
    pub fn of_line(line: &Line) -> Self {
        Self(line.width() as u16)
    }

    pub fn max_lines(lines: &[Line]) -> Self {
        Self(lines.iter().map(|line| line.width() as u16).max().unwrap_or(0))
    }

    pub fn cells(self) -> u16 {
        self.0
    }
}

/// Visible cell width of one rendered line.
pub fn line_width(line: &Line) -> u16 {
    DisplayWidth::of_line(line).cells()
}

/// Widest visible row in `lines`; 0 when empty.
pub fn max_line_width(lines: &[Line]) -> u16 {
    DisplayWidth::max_lines(lines).cells()
}

/// Pads `line` with trailing spaces until it fills `width` display cells.
///
/// Every row of a bubble must overwrite all of its cells: `Block` only
/// paints styles, not symbols, so a short row (e.g. `Rating: Easy`) inside
/// a wider bubble would otherwise leave stale glyphs from previous frames.
pub fn pad_line_to_width(line: &mut Line<'static>, width: u16) {
    let missing = width.saturating_sub(line_width(line));
    if missing > 0 {
        line.spans.push(Span::raw(" ".repeat(missing as usize)));
    }
}

pub fn pad_lines_to_content_width(lines: &mut [Line<'static>]) {
    let content_width = max_line_width(lines);
    for line in lines.iter_mut() {
        pad_line_to_width(line, content_width);
    }
}

/// Constructor gate: no bubble may store ragged rows.
///
/// Wrap first, then pass through here so every stored row already shares
/// one display width before `get_width`/`render` ever sees it.
pub fn uniform_lines(mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    pad_lines_to_content_width(&mut lines);
    debug_assert_uniform(&lines);
    lines
}

/// Debug-only invariant check; call at the top of bubble `render`.
pub fn debug_assert_uniform(lines: &[Line]) {
    debug_assert!(
        lines
            .iter()
            .map(line_width)
            .all(|width| width == max_line_width(lines)),
        "bubble rows must share one display width"
    );
}

/// Horizontal rule exactly `width` display cells wide (`─` is one cell).
pub fn divider_line(width: u16, style: Style) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(width as usize),
        style,
    ))
}

/// Splits one logical `line` into display rows that each fit `max_width`
/// cells, keeping every word's spans (and their styles) intact.
///
/// Words are whitespace-separated runs of styled fragments; a fragment
/// never splits mid-word, so combining marks (e.g. Tamil vowel signs)
/// stay glued to their base character. A lone word wider than `max_width`
/// overflows on its own row instead of being cut.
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

/// Wraps every logical line of `text` into display rows that each fit
/// `max_width` cells, preserving spans and styles end to end.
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
///
/// Keeps whole characters (never splits a UTF-8 boundary) and keeps
/// combining marks glued to their base character: a mark adds no display
/// width, so it never triggers the cut on its own. Appends `suffix` (e.g.
/// `" ..."`) after the cut; the suffix itself is unstyled.
pub fn truncate_line(
    line: &Line<'static>,
    max_width: u16,
    suffix: Option<&str>,
) -> Line<'static> {
    let max = max_width as usize;
    if line.width() <= max {
        return line.clone();
    }
    let suffix = suffix.unwrap_or("");
    let budget = max.saturating_sub(Line::from(suffix).width());
    let mut kept = fresh_row(line);
    let mut kept_width = 0_usize;
    let mut cut = false;
    for span in &line.spans {
        if cut {
            break;
        }
        let mut fragment = String::new();
        for grapheme_char in span.content.chars() {
            fragment.push(grapheme_char);
            if kept_width + Span::raw(fragment.as_str()).width() > budget {
                fragment.pop();
                cut = true;
                break;
            }
        }
        kept_width += Span::raw(fragment.as_str()).width();
        if !fragment.is_empty() {
            kept.spans.push(Span::styled(fragment, span.style));
        }
    }
    kept.spans.push(Span::raw(suffix.to_owned()));
    kept
}

/// A word is a run of non-whitespace fragments; each fragment keeps the
/// style of the span it came from, so mixed-style words keep every style.
fn split_line_into_words(line: &Line<'static>) -> Vec<Vec<Span<'static>>> {
    let mut words: Vec<Vec<Span<'static>>> = Vec::new();
    let mut current_word: Vec<Span<'static>> = Vec::new();
    for span in &line.spans {
        let mut fragment = String::new();
        for grapheme_char in span.content.chars() {
            if grapheme_char.is_whitespace() {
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
                fragment.push(grapheme_char);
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

/// Empty display row that inherits the logical line's style/alignment.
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
    fn short_line_and_empty_input() {
        assert_eq!(rendered(&Text::from("hi"), 10), vec!["hi"]);
        assert_eq!(rendered(&Text::from(""), 10), vec![""]);
        assert_eq!(rendered(&Text::from("   "), 10), vec![""]);
    }

    #[test]
    fn exact_fit_stays_on_one_line() {
        assert_eq!(rendered(&Text::from("hello worl"), 10), vec!["hello worl"]);
        assert_eq!(
            rendered(&Text::from("hello world"), 10),
            vec!["hello", "world"]
        );
    }

    #[test]
    fn wraps_greedily_and_preserves_newlines() {
        assert_eq!(
            rendered(&Text::from("hello world foo"), 10),
            vec!["hello", "world foo"]
        );
        assert_eq!(
            rendered(&Text::from("a  b\n\nc"), 10),
            vec!["a b", "", "c"]
        );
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
    fn truncate_line_keeps_short_tamil_text_whole() {
        // "நன்றி" is 5 chars but only a few display cells; byte length
        // alone would wrongly report it as overflowing a width-10 slot.
        let line = Line::from("நன்றி · nanri");
        assert_eq!(truncate_line(&line, 20, None), line);
        assert_eq!(truncate_line(&line, 20, Some(" ...")), line);
    }

    #[test]
    fn truncate_line_stays_within_display_width() {
        let line = Line::from("நன்றி · nanri");
        let narrowed = truncate_line(&line, 8, Some("…"));
        assert!(narrowed.width() <= 8);
        assert!(narrowed.to_string().ends_with('…'));
        let plain = truncate_line(&line, 4, None);
        assert!(plain.width() <= 4);
    }

    #[test]
    fn truncate_line_preserves_span_style() {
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
        assert_eq!(
            rendered(&Text::from("hi supercalifragilistic yo"), 10),
            vec!["hi", "supercalifragilistic", "yo"]
        );
    }
}
