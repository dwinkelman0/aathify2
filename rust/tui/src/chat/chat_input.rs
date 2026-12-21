use crossterm::event::KeyEvent;
use ratatui::{layout::Rect, text::Line, Frame};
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
        self.render_titled(frame, area, "Input");
    }

    /// Render the input under a custom block `title` (the plain input box
    /// titles itself "Input"; a focused editing flow titles itself after
    /// its mode).
    pub fn render_titled(&self, frame: &mut Frame, area: Rect, title: &str) {
        let block = Block::bordered().title(title.to_string());
        let mut textarea = self.textarea.clone();
        textarea.set_block(block);
        frame.render_widget(&textarea, area);
    }
}
