use itertools::Itertools as _;
use ratatui::{
    layout::{Constraint, Flex, Layout},
    Frame,
};

use crate::chat::{bubble::Bubble, message::Message};

/// Top-level chat view: renders a message list, one bordered bubble each.
///
/// Assistant messages render left-aligned in a rounded block titled "AI".
#[derive(Debug, Clone, Default)]
pub struct ChatView {
    messages: Vec<Message>,
    scroll: usize,
}

impl ChatView {
    /// Build a view over the given messages.
    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages,
            scroll: 0,
        }
    }

    /// View the messages.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }

    /// Current scrollbar position.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Render the view into the frame, stacking bubbles top-down and
    /// drawing a scrollbar in the 1-wide right rail.
    pub fn render(&self, frame: &mut Frame) {
        let area = frame.area();
        let [content, _] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(1)]).areas(area);

        let bubbles = self
            .messages
            .iter()
            .map(|msg| msg.as_bubble(content.width))
            .collect_vec();

        let rows = Layout::vertical(
            bubbles
                .iter()
                .map(Bubble::get_height)
                .map(Constraint::Length),
        )
        .flex(Flex::End)
        .spacing(1)
        .vertical_margin(1)
        .horizontal_margin(3)
        .split(content);

        for (area, bubble) in (*rows).iter().zip(bubbles) {
            frame.render_widget(bubble, *area);
        }
    }
}
