use std::{cell::RefCell, collections::HashMap};

use ratatui::{
    layout::{Alignment, Flex},
    style::{Color, Style},
    text::Line,
};

use crate::chat::bubble::{Bubble, CardBubble, ChatBubble, InfoBubble, InfoPart};
use crate::chat::card::{CardReviewState, Rating};

pub struct Message {
    pub content: MessageContent,
    bubble_cache: RefCell<HashMap<u16, Box<dyn Bubble>>>,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
    UserRequest(Vec<Line<'static>>),
    Info(String),
    CardReview(CardReviewState),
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

    pub fn new_info(text: String) -> Self {
        Self {
            content: MessageContent::Info(text),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_card_review(state: CardReviewState) -> Self {
        Self {
            content: MessageContent::CardReview(state),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn reveal_card(&mut self) {
        if let MessageContent::CardReview(state) = &mut self.content {
            state.phase = crate::chat::card::CardReviewPhase::Revealed;
            self.bubble_cache.borrow_mut().clear();
        }
    }

    pub fn grade_card(&mut self, rating: Rating) {
        if let MessageContent::CardReview(state) = &mut self.content {
            state.phase = crate::chat::card::CardReviewPhase::Graded(rating);
            self.bubble_cache.borrow_mut().clear();
        }
    }

    fn build_bubble(&self, width: u16) -> Box<dyn Bubble> {
        match &self.content {
            MessageContent::AssistantResponse(s) => Box::new(ChatBubble::new(
                s,
                width,
                Style::new().bg(Color::Blue).fg(Color::White),
                Alignment::Left,
                Flex::Start,
            )),
            MessageContent::UserRequest(lines) => Box::new(ChatBubble::new(
                lines
                    .iter()
                    .map(|line| line.to_string())
                    .collect::<Vec<_>>()
                    .join("\n"),
                width,
                Style::new().bg(Color::Gray).fg(Color::Black),
                Alignment::Right,
                Flex::End,
            )),
            MessageContent::CardReview(state) => {
                Box::new(CardBubble::new(state, width))
            }
            MessageContent::Info(s) => Box::new(InfoBubble::new(
                InfoPart {
                    text: s.clone(),
                    style: Style::new().fg(Color::LightYellow).italic(),
                },
                None,
                width,
            )),
        }
    }

    pub fn with_bubble<F: FnOnce(&dyn Bubble) -> R, R>(&self, width: u16, f: F) -> R {
        let mut cache = self.bubble_cache.borrow_mut();
        let bubble = cache
            .entry(width)
            .or_insert_with(|| self.build_bubble(width));
        f(bubble.as_ref())
    }
}
