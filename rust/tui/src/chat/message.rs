use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Rect},
    style::{Color, Style},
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
    UserRequest(String),
}

impl MessageContent {
    pub fn get_alignment(&self) -> Alignment {
        match self {
            MessageContent::AssistantResponse(_) => Alignment::Left,
            MessageContent::UserRequest(_) => Alignment::Right,
        }
    }
}

impl Widget for Message {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let block = Block::bordered().padding(Padding::horizontal(2));
        match self.content {
            MessageContent::AssistantResponse(s) => {
                let style = Style::new().bg(Color::LightBlue);
                Paragraph::new(s)
                    .left_aligned()
                    .block(block.style(style))
                    .render(area, buf);
            }
            MessageContent::UserRequest(s) => {
                let style = Style::new().bg(Color::Gray);
                Paragraph::new(s)
                    .right_aligned()
                    .block(block.style(style))
                    .render(area, buf);
            }
        }
    }
}
