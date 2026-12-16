use crossterm::event::KeyEvent;
use ratatui::{layout::Rect, Frame};
use ratatui_textarea::TextArea;
use ratatui_widgets::block::Block;

#[derive(Debug, Clone, Default)]
pub struct ChatInput {
    textarea: TextArea<'static>,
}

impl ChatInput {
    pub fn handle_key(&mut self, key: KeyEvent) {
        self.textarea.input(key);
    }

    pub fn take(&mut self) -> String {
        let output = self.textarea.yank_text();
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
