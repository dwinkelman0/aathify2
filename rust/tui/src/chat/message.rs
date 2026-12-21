use std::{cell::RefCell, collections::HashMap};

use ratatui::{
    layout::{Alignment, Flex},
    style::{Color, Style},
    text::{Line, Text},
};

use crate::chat::bubble::{Bubble, CardBubble, ChatBubble, InfoBubble, InfoPart, ReplyBubble};
use crate::chat::card::{Card, CardReviewState, Rating};

pub struct Message {
    pub content: MessageContent,
    bubble_cache: RefCell<HashMap<u16, Box<dyn Bubble>>>,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(Text<'static>),
    UserRequest(Vec<Line<'static>>),
    Info(Line<'static>),
    CardReview(CardReviewState),
    CardQuestion { card: Card, question: Text<'static> },
}

impl Message {
    pub fn new_assistant(text: impl Into<Text<'static>>) -> Self {
        Self {
            content: MessageContent::AssistantResponse(text.into()),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_user(lines: Vec<Line<'static>>) -> Self {
        Self {
            content: MessageContent::UserRequest(lines),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_info(line: impl Into<Line<'static>>) -> Self {
        Self {
            content: MessageContent::Info(line.into()),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_card_review(state: CardReviewState) -> Self {
        Self {
            content: MessageContent::CardReview(state),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_card_question(card: Card, question: impl Into<Text<'static>>) -> Self {
        Self {
            content: MessageContent::CardQuestion {
                card,
                question: question.into(),
            },
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn is_card_review(&self) -> bool {
        matches!(self.content, MessageContent::CardReview(_))
    }

    fn set_card_phase(&mut self, phase: crate::chat::card::CardReviewPhase) {
        if let MessageContent::CardReview(state) = &mut self.content {
            state.phase = phase;
            self.bubble_cache.borrow_mut().clear();
        }
    }

    pub fn reveal_card(&mut self) {
        self.set_card_phase(crate::chat::card::CardReviewPhase::Revealed);
    }

    pub fn grade_card(&mut self, rating: Rating) -> bool {
        if self.is_card_review() {
            self.set_card_phase(crate::chat::card::CardReviewPhase::Graded(rating));
            true
        } else {
            false
        }
    }

    fn build_bubble(&self, width: u16) -> Box<dyn Bubble> {
        match &self.content {
            MessageContent::AssistantResponse(text) => Box::new(ChatBubble::new(
                text.clone(),
                width,
                Style::new().bg(Color::Blue).fg(Color::White),
                Alignment::Left,
                Flex::Start,
            )),
            MessageContent::UserRequest(lines) => Box::new(ChatBubble::new(
                lines.clone(),
                width,
                Style::new().bg(Color::Gray).fg(Color::Black),
                Alignment::Right,
                Flex::End,
            )),
            MessageContent::CardReview(state) => {
                Box::new(CardBubble::new(state, width))
            }
            MessageContent::CardQuestion { card, question } => {
                Box::new(ReplyBubble::new(card, question, width))
            }
            MessageContent::Info(line) => Box::new(InfoBubble::new(
                InfoPart {
                    line: line.clone(),
                    style: Style::new().fg(Color::LightYellow).italic(),
                },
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
