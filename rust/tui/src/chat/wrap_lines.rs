use ratatui::text::Line;

pub fn wrap_lines(text: &str, max_width: u16) -> Vec<Line<'static>> {
    let max = max_width as usize;
    let mut lines = Vec::new();
    for text_line in text.split('\n') {
        let mut current = String::new();
        let mut width = 0_usize;
        for word in text_line.split_whitespace() {
            let word_width = Line::from(word).width();
            if !current.is_empty() && width + 1 + word_width > max {
                lines.push(Line::from(std::mem::take(&mut current)));
                width = 0;
            }
            if !current.is_empty() {
                current.push(' ');
                width += 1;
            }
            if current.is_empty() && word_width > max {
                lines.push(Line::from(word.to_owned()));
            } else {
                current.push_str(word);
                width += word_width;
            }
        }
        lines.push(Line::from(std::mem::take(&mut current)));
    }
    lines
}

pub fn truncate(text: &str, max_width: u16, suffix: Option<&str>) -> String {
    if let Some(suffix) = suffix {
        if (text.len() as u16) > max_width {
            format!(
                "{}{}",
                &text[..(max_width as usize - suffix.len() as usize)],
                suffix
            )
        } else {
            text.to_string()
        }
    } else {
        text[..(text.len().min(max_width as usize))].to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(text: &str, max_width: u16) -> Vec<String> {
        wrap_lines(text, max_width)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn short_line_and_empty_input() {
        assert_eq!(rendered("hi", 10), vec!["hi"]);
        assert_eq!(rendered("", 10), vec![""]);
        assert_eq!(rendered("   ", 10), vec![""]);
    }

    #[test]
    fn exact_fit_stays_on_one_line() {
        assert_eq!(rendered("hello worl", 10), vec!["hello worl"]);
        assert_eq!(rendered("hello world", 10), vec!["hello", "world"]);
    }

    #[test]
    fn wraps_greedily_and_preserves_newlines() {
        assert_eq!(rendered("hello world foo", 10), vec!["hello", "world foo"]);
        assert_eq!(rendered("a  b\n\nc", 10), vec!["a b", "", "c"]);
    }

    #[test]
    fn overlong_words_overflow_on_their_own_line() {
        // A lone overlong word is pushed directly, so the trailing flush
        // still emits the (empty) accumulator — preserved from the
        // original implementation.
        assert_eq!(
            rendered("supercalifragilistic", 10),
            vec!["supercalifragilistic", ""]
        );
        assert_eq!(
            rendered("hi supercalifragilistic yo", 10),
            vec!["hi", "supercalifragilistic", "yo"]
        );
    }
}
