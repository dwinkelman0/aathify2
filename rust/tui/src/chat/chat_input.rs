use crossterm::event::KeyEvent;
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::Line,
    Frame,
};
use ratatui_textarea::{TextArea, WrapMode};
use ratatui_widgets::block::Block;

#[derive(Debug, Clone)]
pub struct ChatInput {
    textarea: TextArea<'static>,
}

impl Default for ChatInput {
    fn default() -> Self {
        let mut textarea = TextArea::default();
        textarea.set_wrap_mode(WrapMode::Word);
        Self { textarea }
    }
}

impl ChatInput {
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.textarea.input(key);
    }

    /// Replace the input's content with `text` (single line; newlines are
    /// dropped), leaving the cursor after the inserted text.
    pub fn set_text(&mut self, text: &str) {
        self.textarea.clear();
        for ch in text.chars().filter(|ch| *ch != '\n' && *ch != '\r') {
            self.textarea.insert_char(ch);
        }
    }

    /// The input's current content, without consuming it.
    pub fn text(&self) -> String {
        self.textarea.lines().join("\n")
    }

    pub fn take(&mut self) -> Vec<Line<'static>> {
        let output = self
            .textarea
            .lines()
            .iter()
            .cloned()
            .map(Line::from)
            .collect();
        self.textarea.clear();
        output
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        self.render_inner(frame, area, "Input", None);
    }

    /// Render the input under a custom block `title` (the plain input box
    /// titles itself "Input"; a focused editing flow titles itself after
    /// its mode). This legacy rendering is unchanged: default border and
    /// cursor, as used by the Ask/CardHelp inputs.
    pub fn render_titled(&self, frame: &mut Frame, area: Rect, title: &str) {
        self.render_inner(frame, area, title, None);
    }

    /// Focus-aware variant for multi-field forms: the focused field gets
    /// a Yellow, bold-titled border (Yellow matches the warning/focus
    /// palette elsewhere) and keeps the reversed cursor; unfocused fields
    /// get a dim Gray border/title and no cursor styling at all.
    pub fn render_titled_focused(&self, frame: &mut Frame, area: Rect, title: &str, focused: bool) {
        self.render_inner(frame, area, title, Some(focused));
    }

    fn render_inner(&self, frame: &mut Frame, area: Rect, title: &str, focused: Option<bool>) {
        let mut block = Block::bordered().title(title.to_string());
        if let Some(focused) = focused {
            let style = if focused {
                Style::default().fg(Color::Yellow)
            } else {
                Style::default().fg(Color::Gray)
            };
            block = block.border_style(style);
            let title_style = if focused {
                style.add_modifier(Modifier::BOLD)
            } else {
                style
            };
            block = block.title_style(title_style);
        }
        let mut textarea = self.textarea.clone();
        textarea.set_block(block);
        if focused == Some(false) {
            // Hide the cursor entirely: plain style for the reversed
            // cursor cell and for the (underlined) cursor line. This is
            // a clone, so focused renders keep the default cursor.
            textarea.set_cursor_style(Style::default());
            textarea.set_cursor_line_style(Style::default());
        }
        frame.render_widget(&textarea, area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn rendered_buffer(input: &ChatInput, focused: Option<bool>) -> ratatui::buffer::Buffer {
        let backend = TestBackend::new(20, 3);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                match focused {
                    Some(focused) => input.render_titled_focused(frame, area, "Field", focused),
                    None => input.render_titled(frame, area, "Field"),
                }
            })
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    #[test]
    fn focused_render_highlights_border_and_cursor_unfocused_hides_both() {
        let mut input = ChatInput::default();
        input.set_text("hi");

        let focused = rendered_buffer(&input, Some(true));
        assert_eq!(focused[(0, 0)].fg, Color::Yellow);
        // Cursor cell (after "hi", inside the block) stays reversed.
        assert!(
            focused[(3, 1)].modifier.contains(Modifier::REVERSED),
            "focused cursor must be reversed"
        );

        let unfocused = rendered_buffer(&input, Some(false));
        assert_eq!(unfocused[(0, 0)].fg, Color::Gray);
        assert!(
            !unfocused[(3, 1)].modifier.contains(Modifier::REVERSED),
            "unfocused cursor must have no reversed styling"
        );
        assert!(
            !unfocused[(3, 1)].modifier.contains(Modifier::UNDERLINED),
            "unfocused cursor line must have no underline styling"
        );
    }

    #[test]
    fn legacy_render_titled_keeps_default_border_and_cursor() {
        let mut input = ChatInput::default();
        input.set_text("hi");
        let buf = rendered_buffer(&input, None);
        assert_eq!(buf[(0, 0)].fg, Color::Reset);
        assert!(buf[(3, 1)].modifier.contains(Modifier::REVERSED));
    }
}
