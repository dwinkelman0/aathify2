use std::ops::Range;

use itertools::Itertools as _;
use ratatui::{
    layout::{Constraint, Flex, Layout, Rect},
    text::Line,
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::agent::{PostActionChoice, ProposalChoice, ProposalOutcome, ToolCall};
use crate::chat::card::{CardReviewState, Rating};
use crate::chat::message::{Message, MessageId};

/// Gap between adjacent bubbles, in lines. Must match the `spacing` used in `render`.
const BUBBLE_SPACING: u16 = 1;
/// Margin left and right of the bubble stack.
const HORIZONTAL_MARGIN: u16 = 3;

/// Message-anchored scroll position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollState {
    /// Pinned to the newest message; the tail window fills newest-first.
    #[default]
    Bottom,

    /// Unresolved scroll up from Bottom by N messages. Resolved at render
    /// time (where the viewport is known) so key handling never needs it.
    UpFromBottom(usize),

    /// Pin the Nth message to the top of the screen, and cascade from there.
    Focused(usize),
}

#[derive(Default)]
pub struct ChatHistory {
    messages: Vec<Message>,
    scroll: ScrollState,
    next_id: MessageId,
}

impl ChatHistory {
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        let mut history = Self {
            messages: Vec::new(),
            scroll: ScrollState::Bottom,
            next_id: 1,
        };
        for message in messages {
            history.push_message(message);
        }
        history
    }

    fn push_message(&mut self, mut message: Message) -> MessageId {
        let id = self.next_id;
        self.next_id += 1;
        message.id = id;
        self.messages.push(message);
        self.scroll_to_bottom();
        id
    }

    pub fn submit_user_message(&mut self, lines: Vec<Line<'static>>) {
        self.push_message(Message::new_user(lines));
    }

    pub fn push_assistant_message(&mut self, text: String) {
        self.push_message(Message::new_assistant(text));
    }

    pub fn push_info_message(&mut self, text: String) {
        self.push_message(Message::new_info(text));
    }

    pub fn push_card_review(&mut self, state: CardReviewState) {
        self.push_message(Message::new_card_review(state));
    }

    pub fn push_card_question(
        &mut self,
        card: crate::chat::card::Card,
        question: impl Into<ratatui::text::Text<'static>>,
    ) {
        self.push_message(Message::new_card_question(card, question));
    }

    pub fn push_streaming_message(&mut self) -> MessageId {
        self.push_message(Message::new_streaming())
    }

    pub fn append_to_streaming(&mut self, id: MessageId, chunk: &str) -> bool {
        if let Some(message) = self
            .messages
            .iter_mut()
            .find(|message| message.id == id && message.is_streaming_active())
        {
            message.append_streaming(chunk);
            self.scroll_to_bottom();
            true
        } else {
            false
        }
    }

    /// Remove the message with `id`, keeping scroll state sane: Bottom
    /// (and the unresolved UpFromBottom placeholder, which re-resolves
    /// from the tail at render) stay as they are; a Focused pin shifts
    /// down when an earlier message goes, clamps to the last message
    /// when it would fall off the end, and resets to Bottom when the
    /// history empties. Returns false when no message has `id`.
    pub fn remove_message(&mut self, id: MessageId) -> bool {
        let Some(index) = self.messages.iter().position(|message| message.id == id) else {
            return false;
        };
        self.messages.remove(index);
        if let ScrollState::Focused(pinned) = self.scroll {
            self.scroll = if self.messages.is_empty() {
                ScrollState::Bottom
            } else if pinned >= self.messages.len() {
                ScrollState::Focused(self.messages.len() - 1)
            } else if index < pinned {
                ScrollState::Focused(pinned - 1)
            } else {
                ScrollState::Focused(pinned)
            };
        }
        true
    }

    /// Finish the streaming message with `id`. An empty or
    /// whitespace-only stream (a tool-call-only reply that streamed no
    /// text) is removed entirely — an empty bubble is never persisted;
    /// a non-empty stream finishes as an ordinary inactive message.
    /// Returns false when no message with `id` is streaming-active.
    pub fn finish_streaming(&mut self, id: MessageId) -> bool {
        let blank = self
            .messages
            .iter()
            .find(|message| message.id == id && message.is_streaming_active())
            .map(|message| message.is_streaming_blank());
        match blank {
            None => false,
            Some(true) => self.remove_message(id),
            Some(false) => {
                if let Some(message) = self
                    .messages
                    .iter_mut()
                    .find(|message| message.id == id && message.is_streaming_active())
                {
                    message.finish_streaming();
                }
                self.scroll_to_bottom();
                true
            }
        }
    }

    /// Fail the streaming message with `id`: finish it, then post `error`
    /// as an info bubble right below the finished stream. Returns false —
    /// pushing nothing — when no message with `id` is streaming-active.
    pub fn fail_streaming(&mut self, id: MessageId, error: impl Into<String>) -> bool {
        if self.finish_streaming(id) {
            self.push_info_message(error.into());
            true
        } else {
            false
        }
    }

    /// Push a pending tool proposal (selection defaults to `Yes`) and
    /// return its message id.
    pub fn push_tool_proposal(&mut self, call: ToolCall) -> MessageId {
        self.push_message(Message::new_tool_proposal(call))
    }

    /// Move the selection of the proposal with `id`. Returns false when no
    /// such message exists or it is no longer pending.
    pub fn set_proposal_selection(&mut self, id: MessageId, choice: ProposalChoice) -> bool {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.set_proposal_selection(choice)
        } else {
            false
        }
    }

    /// Resolve the proposal with `id` under `outcome`. Returns false when
    /// no such message exists or it is not a tool proposal.
    pub fn resolve_tool_proposal(&mut self, id: MessageId, outcome: ProposalOutcome) -> bool {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.resolve_proposal(outcome)
        } else {
            false
        }
    }

    /// The newest still-pending tool proposal — its id, proposed call, and
    /// current selection — or `None` when no proposal awaits a choice.
    pub fn pending_tool_proposal(&self) -> Option<(MessageId, ToolCall, ProposalChoice)> {
        self.messages.iter().rev().find_map(|message| {
            if let crate::chat::message::MessageContent::ToolProposal {
                call,
                outcome: ProposalOutcome::Pending { selection },
            } = &message.content
            {
                Some((message.id, call.clone(), *selection))
            } else {
                None
            }
        })
    }

    /// Push a pending post-action prompt (selection defaults to
    /// `ContinueReview`) and return its message id.
    pub fn push_continue_prompt(
        &mut self,
        summary: impl Into<String>,
        suggest_label: impl Into<String>,
    ) -> MessageId {
        self.push_message(Message::new_continue_prompt(summary, suggest_label))
    }

    /// Move the selection of the continue prompt with `id`. Returns
    /// false when no such message exists or it is already resolved.
    pub fn set_continue_selection(&mut self, id: MessageId, choice: PostActionChoice) -> bool {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.set_continue_selection(choice)
        } else {
            false
        }
    }

    /// Resolve the continue prompt with `id` under `choice`. Returns
    /// false when no such message exists or it is not a continue prompt.
    pub fn resolve_continue_prompt(&mut self, id: MessageId, choice: PostActionChoice) -> bool {
        if let Some(message) = self.messages.iter_mut().find(|message| message.id == id) {
            message.resolve_continue_prompt(choice)
        } else {
            false
        }
    }

    /// The newest still-pending continue prompt — its id and current
    /// selection — or `None` when no prompt awaits a choice.
    pub fn pending_continue_prompt(&self) -> Option<(MessageId, PostActionChoice)> {
        self.messages.iter().rev().find_map(|message| {
            if let crate::chat::message::MessageContent::ContinuePrompt {
                selection,
                chosen: None,
                ..
            } = &message.content
            {
                Some((message.id, *selection))
            } else {
                None
            }
        })
    }

    /// Grade the most recent card review, recording the planned interval
    /// to its next review (rendered on the card's rating line). Returns
    /// false — grading nothing — when no card review is in the history.
    pub fn grade_current_card(&mut self, rating: Rating, next_interval_days: f64) -> bool {
        if let Some(message) = self
            .messages
            .iter_mut()
            .rev()
            .find(|message| message.is_card_review())
        {
            message.grade_card(rating, next_interval_days);
            self.scroll_to_bottom();
            true
        } else {
            false
        }
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = ScrollState::Bottom;
    }

    /// Count how many messages from `iter` fit in `rect`, newest of the
    /// iterator first. Only gaps *between* bubbles cost spacing.
    fn fill_height<'m>(&self, iter: impl Iterator<Item = &'m Message>, rect: Rect) -> usize {
        let mut used: u16 = 0;
        let mut count = 0;
        for message in iter {
            let bubble_height = message.with_bubble(rect.width, |bubble| bubble.get_height());
            let need = bubble_height + if count == 0 { 0 } else { BUBBLE_SPACING };
            if used + need > rect.height {
                break;
            }
            used += need;
            count += 1;
        }
        count
    }

    /// Start index of the Bottom tail window: the newest-first fill.
    fn tail_top(&self, rect: Rect) -> usize {
        let len = self.messages.len();
        len - self.fill_height(self.messages.iter().rev(), rect)
    }

    /// Resolve the visible message window for `rect`.
    ///
    /// Placeholder states ([`ScrollState::UpFromBottom`]) are resolved into
    /// [`ScrollState::Focused`] / [`ScrollState::Bottom`] here so key
    /// handling never needs the viewport.
    fn get_bubble_range(&mut self, rect: Rect) -> Range<usize> {
        let len = self.messages.len();
        if len > 0 {
            match self.scroll {
                ScrollState::Bottom => {
                    let n = self.fill_height(self.messages.iter().rev(), rect);
                    (if n >= len { 0 } else { len - n - 1 })..len
                }
                ScrollState::UpFromBottom(above) => {
                    let tail_top = self.tail_top(rect);
                    self.scroll = ScrollState::Focused(tail_top.saturating_sub(above));
                    self.get_bubble_range(rect)
                }
                ScrollState::Focused(i) => {
                    let i = i.min(len);
                    let tail_top = self.tail_top(rect);
                    if i >= tail_top {
                        self.scroll = ScrollState::Bottom;
                        return self.get_bubble_range(rect);
                    }
                    let n = self.fill_height(self.messages[i..].iter(), rect);
                    i..(i + n + 1).min(len)
                }
            }
        } else {
            0..0
        }
    }

    /// Scroll up (toward older messages): the top pin moves to a *smaller*
    /// message index.
    pub fn scroll_up(&mut self, n: usize) {
        if self.messages.is_empty() {
            self.scroll = ScrollState::Bottom;
            return;
        }
        match self.scroll {
            ScrollState::Bottom => {
                self.scroll = ScrollState::UpFromBottom(n);
            }
            ScrollState::UpFromBottom(above) => {
                self.scroll = ScrollState::UpFromBottom(above + n);
            }
            ScrollState::Focused(i) => {
                self.scroll = ScrollState::Focused(i.saturating_sub(n));
            }
        }
    }

    /// Scroll down (toward newer messages). A [`ScrollState::Focused`] pin
    /// just moves to a larger index; the render-time snap covers the tail,
    /// so no viewport is needed here.
    pub fn scroll_down(&mut self, n: usize) {
        if self.messages.is_empty() {
            self.scroll = ScrollState::Bottom;
            return;
        }
        match self.scroll {
            ScrollState::Bottom => {}
            ScrollState::UpFromBottom(above) => {
                if above <= n {
                    self.scroll = ScrollState::Bottom;
                } else {
                    self.scroll = ScrollState::UpFromBottom(above - n);
                }
            }
            ScrollState::Focused(i) => {
                self.scroll = ScrollState::Focused(i.saturating_add(n));
            }
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect) {
        let [content_area, gutter_area] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(1)]).areas(area);

        let bubble_area = content_area;

        // Only Bottom and Focused scroll states are possible after this call.
        let range = self.get_bubble_range(content_area);

        let heights: Vec<u16> = range
            .clone()
            .map(|idx| {
                self.messages[idx].with_bubble(content_area.width, |bubble| bubble.get_height())
            })
            .collect_vec();

        if !heights.is_empty() {
            let mut total_height: u16 = 0;
            let constrainer = |height: u16| {
                total_height += height;
                let constraint = if total_height > bubble_area.height {
                    Constraint::Min(0)
                } else {
                    Constraint::Length(height)
                };
                total_height += BUBBLE_SPACING;
                constraint
            };

            let rows = match self.scroll {
                ScrollState::Bottom => {
                    let mut constraints =
                        heights.iter().rev().copied().map(constrainer).collect_vec();
                    constraints.reverse();
                    Layout::vertical(constraints.clone()).flex(Flex::End)
                }
                ScrollState::Focused(_) | ScrollState::UpFromBottom(_) => {
                    Layout::vertical(heights.iter().copied().map(constrainer)).flex(Flex::Start)
                }
            }
            .spacing(BUBBLE_SPACING)
            .horizontal_margin(HORIZONTAL_MARGIN)
            .split(bubble_area);
            for (idx, row) in range.clone().zip(rows.iter()) {
                self.messages[idx].with_bubble(content_area.width, |bubble| {
                    bubble.render(*row, frame.buffer_mut());
                });
            }
        }

        let viewport_height = bubble_area.height as usize;
        let (bubble_starting_positions, content_length) = {
            let mut positions = Vec::new();
            let mut total_height: usize = 0;
            for bubble in self.messages.iter() {
                positions.push(total_height);
                total_height += (bubble.with_bubble(content_area.width, |b| b.get_height())
                    + BUBBLE_SPACING) as usize;
            }
            (
                positions,
                total_height.saturating_sub(BUBBLE_SPACING as usize),
            )
        };

        let position = match self.scroll {
            ScrollState::Bottom | ScrollState::UpFromBottom(_) => {
                content_length.saturating_sub(viewport_height)
            }
            ScrollState::Focused(n) => bubble_starting_positions.get(n).copied().unwrap_or(0),
        };

        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            gutter_area,
            &mut ScrollbarState::new(content_length.saturating_sub(viewport_height))
                .position(position)
                .viewport_content_length(viewport_height),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    const WIDTH: u16 = 40;
    const HEIGHT: u16 = 10;

    /// Ten single-line messages; the tail window holds the newest two.
    fn ten_messages() -> Vec<Message> {
        (0..10)
            .map(|i| Message::new_assistant(format!("message {i}")))
            .collect()
    }

    fn rendered(history: &mut ChatHistory) -> String {
        let backend = TestBackend::new(WIDTH, HEIGHT);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| history.render(frame, frame.area()))
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn tail_pins_newest() {
        let mut history = ChatHistory::new(ten_messages());
        let text = rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Bottom);
        assert!(text.contains("message 9"), "tail must show newest");
        assert!(!text.contains("message 0"), "tail must not show oldest");
    }

    #[test]
    fn scroll_up_reveals_older() {
        let mut history = ChatHistory::new(ten_messages());
        history.scroll_up(1);
        let text = rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Focused(7));
        assert!(text.contains("message 7"), "must reveal older message");
        assert!(!text.contains("message 9"), "newest scrolls out");
    }

    #[test]
    fn scroll_down_returns_to_bottom() {
        let mut history = ChatHistory::new(ten_messages());
        history.scroll_up(1);
        rendered(&mut history);
        history.scroll_down(1);
        let text = rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Bottom);
        assert!(text.contains("message 9"));
        assert!(!text.contains("message 7"));
    }

    #[test]
    fn focus_inside_tail_snaps_sooner() {
        let mut history = ChatHistory::new(ten_messages());
        // Up 1 lands one above the tail; down 1 re-enters it and snaps.
        history.scroll_up(1);
        rendered(&mut history);
        history.scroll_down(1);
        rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Bottom);

        // Up 5 / down 4 stays a full step above the tail: still focused.
        let mut history = ChatHistory::new(ten_messages());
        history.scroll_up(5);
        rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Focused(3));
        history.scroll_down(4);
        let text = rendered(&mut history);
        assert_eq!(history.scroll, ScrollState::Focused(7));
        assert!(text.contains("message 7"));
        assert!(!text.contains("message 9"));
    }

    #[test]
    fn streaming_append_and_finish_are_id_scoped() {
        fn stream_text(history: &ChatHistory, id: MessageId) -> String {
            history
                .messages
                .iter()
                .find(|message| message.id == id)
                .map(|message| match &message.content {
                    crate::chat::message::MessageContent::Streaming { text, .. } => text
                        .lines
                        .iter()
                        .map(|line| line.to_string())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::from("<not streaming>"),
                })
                .unwrap_or_default()
        }

        let mut history = ChatHistory::new([Message::new_assistant("hello".to_string())]);
        let first = history.push_streaming_message();
        let second = history.push_streaming_message();
        assert_eq!((first, second), (2, 3));

        assert!(history.append_to_streaming(second, "world"));
        assert_eq!(stream_text(&history, second), "world");
        assert_eq!(stream_text(&history, first), "");
        assert!(!history.append_to_streaming(9999, "nope"));

        // `first` never received text: finishing it removes it outright
        // instead of leaving an empty bubble.
        assert!(history.finish_streaming(first));
        assert!(history.messages.iter().all(|message| message.id != first));
        assert_eq!(history.messages.len(), 2);
        assert!(!history.append_to_streaming(first, "late"));
        assert!(history.append_to_streaming(second, "!"));
        assert_eq!(stream_text(&history, second), "world!");
        assert!(history.finish_streaming(second));
        assert!(!history.finish_streaming(second));
    }

    #[test]
    fn fail_streaming_finishes_and_posts_error_below() {
        let mut history = ChatHistory::new([Message::new_assistant("hello".to_string())]);
        let id = history.push_streaming_message();
        assert!(history.append_to_streaming(id, "partial"));

        assert!(history.fail_streaming(id, "boom"));

        let failed = history
            .messages
            .iter()
            .find(|message| message.id == id)
            .expect("failed stream still in history");
        assert!(!failed.is_streaming_active());
        assert!(!history.append_to_streaming(id, "late"));
        assert!(!history.finish_streaming(id));

        match &history.messages.last().expect("error bubble").content {
            crate::chat::message::MessageContent::Info(line) => {
                let text = line
                    .spans
                    .iter()
                    .map(|span| span.content.to_string())
                    .collect::<String>();
                assert!(text.contains("boom"));
            }
            other => panic!("expected an Info message, got {other:?}"),
        }

        let count = history.messages.len();
        assert!(!history.fail_streaming(9999, "ignored"));
        assert_eq!(history.messages.len(), count);
    }

    #[test]
    fn finish_empty_streaming_removes_message() {
        let mut history = ChatHistory::new([Message::new_assistant("hello".to_string())]);
        let id = history.push_streaming_message();
        assert_eq!(history.messages.len(), 2);

        assert!(history.finish_streaming(id));
        assert_eq!(history.messages.len(), 1);
        assert!(!history.append_to_streaming(id, "late"));
        assert!(!history.finish_streaming(id));
    }

    #[test]
    fn finish_whitespace_only_streaming_removes_message() {
        let mut history = ChatHistory::new(Vec::<Message>::new());
        let id = history.push_streaming_message();
        assert!(history.append_to_streaming(id, "  \n \t"));

        assert!(history.finish_streaming(id));
        assert!(history.messages.is_empty());
        assert_eq!(history.scroll, ScrollState::Bottom);
    }

    #[test]
    fn finish_nonempty_streaming_keeps_message_inactive() {
        let mut history = ChatHistory::new(Vec::<Message>::new());
        let id = history.push_streaming_message();
        assert!(history.append_to_streaming(id, "hi"));
        assert!(history.finish_streaming(id));

        let kept = history
            .messages
            .iter()
            .find(|message| message.id == id)
            .expect("non-empty stream stays");
        assert!(kept.is_streaming());
        assert!(!kept.is_streaming_active());
        assert!(!history.append_to_streaming(id, "late"));
    }

    #[test]
    fn fail_empty_streaming_removes_it_and_posts_info() {
        let mut history = ChatHistory::new([Message::new_assistant("hello".to_string())]);
        let id = history.push_streaming_message();

        assert!(history.fail_streaming(id, "boom"));

        assert!(history.messages.iter().all(|message| message.id != id));
        assert_eq!(history.messages.len(), 2);
        assert!(matches!(
            history.messages.last().expect("error bubble").content,
            crate::chat::message::MessageContent::Info(_)
        ));
    }

    #[test]
    fn remove_last_message_clamps_focused_scroll() {
        let mut history = ChatHistory::new(ten_messages());
        let id = history.push_streaming_message();
        history.scroll = ScrollState::Focused(history.messages.len() - 1);

        assert!(history.finish_streaming(id));
        assert_eq!(
            history.scroll,
            ScrollState::Focused(history.messages.len() - 1)
        );
        assert!(!history.remove_message(id));
    }

    #[test]
    fn new_messages_reset_to_bottom() {
        let mut history = ChatHistory::new(ten_messages());
        history.scroll_up(3);
        rendered(&mut history);
        assert!(matches!(history.scroll, ScrollState::Focused(_)));

        history.submit_user_message(vec![Line::from("hello")]);
        assert_eq!(history.scroll, ScrollState::Bottom);

        history.scroll_up(3);
        rendered(&mut history);
        history.push_assistant_message("fresh answer".to_string());
        assert_eq!(history.scroll, ScrollState::Bottom);
        let text = rendered(&mut history);
        assert!(text.contains("fresh answer"));
    }
}
