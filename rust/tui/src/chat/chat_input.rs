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
        let block = Block::bordered().title("Input");
        let mut textarea = self.textarea.clone();
        textarea.set_block(block);
        frame.render_widget(&textarea, area);
    }
}
