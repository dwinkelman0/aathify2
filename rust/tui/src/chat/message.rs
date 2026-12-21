use std::{cell::RefCell, collections::HashMap};

use ratatui::text::{Line, Span, Text};

use crate::agent::{PostActionChoice, ProposalChoice, ProposalOutcome, ToolCall};
use crate::chat::bubble::{
    Bubble, CardBubble, ChatBubble, ContinuePromptBubble, InfoBubble, ProposalBubble, ReplyBubble,
    StreamingBubble,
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
    CardQuestion {
        card: Card,
        question: Text<'static>,
    },
    Streaming {
        text: Text<'static>,
        active: bool,
    },
    ToolProposal {
        call: ToolCall,
        outcome: ProposalOutcome,
    },
    ContinuePrompt {
        summary: String,
        suggest_label: String,
        selection: PostActionChoice,
        chosen: Option<PostActionChoice>,
    },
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

    /// A proposed tool call awaiting approval: starts pending with the
    /// `Yes` choice selected, so pressing Enter approves it.
    pub fn new_tool_proposal(call: ToolCall) -> Self {
        Self {
            id: 0,
            content: MessageContent::ToolProposal {
                call,
                outcome: ProposalOutcome::Pending {
                    selection: ProposalChoice::Yes,
                },
            },
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn is_tool_proposal(&self) -> bool {
        matches!(self.content, MessageContent::ToolProposal { .. })
    }

    /// Move the dialogue selection of a pending proposal. Returns false
    /// when this message is not a proposal or is no longer pending.
    pub fn set_proposal_selection(&mut self, choice: ProposalChoice) -> bool {
        if let MessageContent::ToolProposal {
            outcome: ProposalOutcome::Pending { selection },
            ..
        } = &mut self.content
        {
            *selection = choice;
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    /// Resolve a proposal with `outcome` (approved, rejected, modified, or
    /// failed). Returns false when this message is not a proposal.
    pub fn resolve_proposal(&mut self, outcome: ProposalOutcome) -> bool {
        if let MessageContent::ToolProposal { outcome: slot, .. } = &mut self.content {
            *slot = outcome;
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    /// A post-action prompt after an approved tool call: starts pending
    /// with `ContinueReview` selected, so Enter resumes review.
    pub fn new_continue_prompt(
        summary: impl Into<String>,
        suggest_label: impl Into<String>,
    ) -> Self {
        Self {
            id: 0,
            content: MessageContent::ContinuePrompt {
                summary: summary.into(),
                suggest_label: suggest_label.into(),
                selection: PostActionChoice::ContinueReview,
                chosen: None,
            },
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn is_continue_prompt(&self) -> bool {
        matches!(self.content, MessageContent::ContinuePrompt { .. })
    }

    /// Move the post-action selection. Returns false when this message
    /// is not an unresolved continue prompt.
    pub fn set_continue_selection(&mut self, choice: PostActionChoice) -> bool {
        if let MessageContent::ContinuePrompt {
            selection, chosen, ..
        } = &mut self.content
        {
            if chosen.is_some() {
                return false;
            }
            *selection = choice;
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    /// Resolve a post-action prompt under `choice`. Returns false when
    /// this message is not a continue prompt.
    pub fn resolve_continue_prompt(&mut self, choice: PostActionChoice) -> bool {
        if let MessageContent::ContinuePrompt {
            selection, chosen, ..
        } = &mut self.content
        {
            *selection = choice;
            *chosen = Some(choice);
            self.bubble_cache.borrow_mut().clear();
            true
        } else {
            false
        }
    }

    pub fn is_streaming(&self) -> bool {
        matches!(self.content, MessageContent::Streaming { .. })
    }

    pub fn is_streaming_active(&self) -> bool {
        matches!(self.content, MessageContent::Streaming { active: true, .. })
    }

    /// Whether this message is a streaming bubble whose text so far is
    /// empty or whitespace-only (no appends, or only blank chunks).
    /// [`ChatHistory`](super::chat_history::ChatHistory) removes such
    /// messages on finish instead of leaving an empty bubble behind.
    pub fn is_streaming_blank(&self) -> bool {
        matches!(&self.content, MessageContent::Streaming { text, .. }
            if text.lines.iter().all(|line| line.to_string().trim().is_empty()))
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
            MessageContent::AssistantResponse(text) => {
                Box::new(ChatBubble::new_assistant(text.clone(), width))
            }
            MessageContent::UserRequest(lines) => {
                Box::new(ChatBubble::new_user(lines.clone(), width))
            }
            MessageContent::CardReview(state) => Box::new(CardBubble::new(state, width)),
            MessageContent::CardQuestion { card, question } => {
                Box::new(ReplyBubble::new(card, question, width))
            }
            MessageContent::Streaming { text, active } => {
                Box::new(StreamingBubble::new(text, *active, width))
            }
            MessageContent::Info(line) => Box::new(InfoBubble::new(line.clone(), width)),
            MessageContent::ToolProposal { call, outcome } => {
                Box::new(ProposalBubble::new(call, outcome, width))
            }
            MessageContent::ContinuePrompt {
                summary,
                suggest_label,
                selection,
                chosen,
            } => Box::new(ContinuePromptBubble::new(
                summary,
                suggest_label,
                *selection,
                *chosen,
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
