use ratatui::{
    layout::{Alignment, Constraint, Direction, Flex, Layout, Rect},
    style::Color,
};

use crate::chat::bubble::Bubble;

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

fn generate_lines(text: &str, max_width: u16) -> Vec<String> {
    let text_lines = text.split('\n');
    let mut lines = Vec::new();
    for text_line in text_lines {
        let words = text_line.split_whitespace();
        let mut current_line = String::new();
        for word in words {
            if current_line.len() + word.len() + 1 > max_width as usize {
                lines.push(current_line);
                current_line = String::from(word);
            } else {
                if current_line.len() > 0 {
                    current_line += " ";
                }
                current_line += word;
            }
        }
        lines.push(current_line);
    }
    lines
}

impl Message {
    pub fn as_bubble(&self, max_width: u16) -> Bubble {
        let layout = Layout::new(Direction::Horizontal, [Constraint::Percentage(60)]);
        let [content] = layout.areas(Rect::new(0, 0, max_width, 1));
        let max_width = content.width.min(100);

        match &self.content {
            MessageContent::AssistantResponse(s) => Bubble {
                lines: generate_lines(s, max_width),
                bg: Color::Blue,
                fg: Color::White,
                alignment: Alignment::Left,
                flex: Flex::Start,
            },
            MessageContent::UserRequest(s) => Bubble {
                lines: generate_lines(s, max_width),
                bg: Color::Gray,
                fg: Color::Black,
                alignment: Alignment::Right,
                flex: Flex::End,
            },
        }
    }
}
