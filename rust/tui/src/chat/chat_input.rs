use ratatui::{layout::Rect, Frame};
use ratatui_textarea::TextArea;
use ratatui_widgets::block::Block;

#[derive(Debug, Clone, Default)]
pub struct ChatInput {
    text: String,
}

impl ChatInput {
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered().title("Input");
        let mut textarea = TextArea::new(vec![self.text.clone()]);
        textarea.set_block(block);
        frame.render_widget(&textarea, area);
    }
}
