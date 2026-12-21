use std::{cell::RefCell, collections::HashMap};

use ratatui::{
    layout::{Alignment, Flex},
    style::{Color, Style},
    text::{Line, Span, Text},
};

use crate::chat::bubble::{
    Bubble, CardBubble, ChatBubble, InfoBubble, InfoPart, ReplyBubble, StreamingBubble,
};
use crate::chat::card::{Card, CardReviewState, Rating};

pub type MessageId = u64;

pub struct Message {
    pub id: MessageId,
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
    Streaming { text: Text<'static>, active: bool },
}

impl Message {
    pub fn new_assistant(text: impl Into<Text<'static>>) -> Self {
        Self {
            id: 0,
            content: MessageContent::AssistantResponse(text.into()),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_user(lines: Vec<Line<'static>>) -> Self {
        Self {
            id: 0,
            content: MessageContent::UserRequest(lines),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_info(line: impl Into<Line<'static>>) -> Self {
        Self {
            id: 0,
            content: MessageContent::Info(line.into()),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_card_review(state: CardReviewState) -> Self {
        Self {
            id: 0,
            content: MessageContent::CardReview(state),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_card_question(card: Card, question: impl Into<Text<'static>>) -> Self {
        Self {
            id: 0,
            content: MessageContent::CardQuestion {
                card,
                question: question.into(),
            },
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_streaming() -> Self {
        Self {
            id: 0,
            content: MessageContent::Streaming {
                text: Text::default(),
                active: true,
            },
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn is_streaming(&self) -> bool {
        matches!(self.content, MessageContent::Streaming { .. })
    }

    pub fn is_streaming_active(&self) -> bool {
        matches!(self.content, MessageContent::Streaming { active: true, .. })
    }

    /// Appends `chunk` to the streaming text, starting a new line at each
    /// `\n`. Returns false when this message is not streaming.
    pub fn append_streaming(&mut self, chunk: &str) -> bool {
        if let MessageContent::Streaming { text, .. } = &mut self.content {
            let mut parts = chunk.split('\n');
            if let Some(first) = parts.next() {
                if first.is_empty() {
                    if text.lines.is_empty() {
                        text.lines.push(Line::default());
                    }
                } else if text.lines.is_empty() {
                    text.lines.push(Line::from(first.to_string()));
                } else if let Some(last) = text.lines.last_mut() {
                    last.spans.push(Span::raw(first.to_string()));
                }
                for part in parts {
                    if part.is_empty() {
                        text.lines.push(Line::default());
                    } else {
                        text.lines.push(Line::from(part.to_string()));
                    }
                }
            }
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    /// Marks the stream done so the cursor disappears. Returns false when
    /// this message is not streaming.
    pub fn finish_streaming(&mut self) -> bool {
        if let MessageContent::Streaming { active, .. } = &mut self.content {
            *active = false;
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    pub fn is_card_review(&self) -> bool {
        matches!(self.content, MessageContent::CardReview(_))
    }

    fn set_card_phase(
        &mut self,
        phase: crate::chat::card::CardReviewPhase,
        next_interval_days: Option<f64>,
    ) {
        if let MessageContent::CardReview(state) = &mut self.content {
            state.phase = phase;
            state.next_interval_days = next_interval_days;
            self.bubble_cache.borrow_mut().clear();
        }
    }

    pub fn reveal_card(&mut self) {
        self.set_card_phase(crate::chat::card::CardReviewPhase::Revealed, None);
    }

    /// Grade the card under review, recording the planned interval to its
    /// next review (shown on the rating line). Returns false when this
    /// message is not a card review.
    pub fn grade_card(&mut self, rating: Rating, next_interval_days: f64) -> bool {
        if self.is_card_review() {
            self.set_card_phase(
                crate::chat::card::CardReviewPhase::Graded(rating),
                Some(next_interval_days),
            );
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
            MessageContent::CardReview(state) => Box::new(CardBubble::new(state, width)),
            MessageContent::CardQuestion { card, question } => {
                Box::new(ReplyBubble::new(card, question, width))
            }
            MessageContent::Streaming { text, active } => {
                Box::new(StreamingBubble::new(text, *active, width))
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
