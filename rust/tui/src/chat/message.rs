use std::{cell::RefCell, collections::HashMap};

use ratatui::{
    layout::{Alignment, Flex},
    style::{Color, Style},
    text::Line,
};

use crate::chat::{
    bubble::{Bubble, ChatBubble},
    wrap_lines::wrap_lines,
};

#[derive(Debug, Clone)]
pub struct Message {
    pub content: MessageContent,
    bubble_cache: RefCell<HashMap<u16, ChatBubble>>,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
    UserRequest(Vec<Line<'static>>),
}

impl Message {
    pub fn new_assistant(text: String) -> Self {
        Self {
            content: MessageContent::AssistantResponse(text),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_user(lines: Vec<Line<'static>>) -> Self {
        Self {
            content: MessageContent::UserRequest(lines),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    fn build_bubble(&self, width: u16) -> ChatBubble {
        match &self.content {
            MessageContent::AssistantResponse(s) => ChatBubble {
                lines: wrap_lines(s, width),
                style: Style::new().bg(Color::Blue).fg(Color::White),
                alignment: Alignment::Left,
                flex: Flex::Start,
            },
            MessageContent::UserRequest(lines) => ChatBubble {
                lines: lines
                    .iter()
                    .flat_map(|line| wrap_lines(&line.to_string(), width))
                    .collect(),
                style: Style::new().bg(Color::Gray).fg(Color::Black),
                alignment: Alignment::Right,
                flex: Flex::End,
            },
        }
    }

    pub fn with_bubble<F: FnOnce(&dyn Bubble) -> R, R>(&self, width: u16, f: F) -> R {
        let mut cache = self.bubble_cache.borrow_mut();
        let bubble = cache
            .entry(width)
            .or_insert_with(|| self.build_bubble(width));
        f(bubble)
    }
}
