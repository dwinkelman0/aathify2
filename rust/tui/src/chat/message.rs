use ratatui::{
    layout::{Alignment, Constraint, Direction, Flex, Layout, Rect},
    style::Color,
    text::Line,
};

use crate::chat::{bubble::Bubble, wrap_lines::wrap_lines};

#[derive(Debug, Clone)]
pub struct Message {
    pub content: MessageContent,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
    UserRequest(Vec<Line<'static>>),
}

impl Message {
    pub fn as_bubble(&self, max_width: u16) -> Bubble {
        let layout = Layout::new(Direction::Horizontal, [Constraint::Percentage(60)]);
        let [content] = layout.areas(Rect::new(0, 0, max_width, 1));
        let max_width = content.width.min(100);

        match &self.content {
            MessageContent::AssistantResponse(s) => Bubble {
                lines: wrap_lines(s, max_width),
                bg: Color::Blue,
                fg: Color::White,
                alignment: Alignment::Left,
                flex: Flex::Start,
            },
            MessageContent::UserRequest(lines) => Bubble {
                lines: lines
                    .iter()
                    .flat_map(|line| wrap_lines(&line.to_string(), max_width))
                    .collect(),
                bg: Color::Gray,
                fg: Color::Black,
                alignment: Alignment::Right,
                flex: Flex::End,
            },
        }
    }
}
