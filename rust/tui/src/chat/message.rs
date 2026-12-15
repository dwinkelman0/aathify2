use ratatui::{
    buffer::Buffer,
    layout::Rect,
    widgets::{Block, Padding, Paragraph, Widget},
};

#[derive(Debug, Clone)]
pub struct Message {
    pub content: MessageContent,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
}

impl Widget for Message {
    fn render(self, area: Rect, buf: &mut Buffer) {
        match self.content {
            MessageContent::AssistantResponse(s) => {
                let block = Block::bordered().padding(Padding::left(2));
                Paragraph::new(s)
                    .alignment(ratatui::layout::Alignment::Left)
                    .block(block)
                    .render(area, buf);
            }
        }
    }
}
