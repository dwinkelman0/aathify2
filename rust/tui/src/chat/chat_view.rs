use ratatui::{
    layout::{Constraint, Flex, Layout},
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::chat::message::Message;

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
        let [content, rail] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(1)]).areas(area);

        if content.width == 0 || content.height == 0 {
            return;
        }

        let heights: Vec<u16> = self
            .messages
            .iter()
            .map(|msg| msg.height(content.width))
            .collect();
        let total_height: usize = heights.iter().map(|h| usize::from(*h)).sum();

        let rows = Layout::vertical(heights.iter().map(|h| Constraint::Length(*h)))
            .flex(Flex::Start)
            .spacing(1)
            .vertical_margin(1)
            .split(content);
        for (msg, chunk) in self.messages.iter().zip(rows.iter()) {
            frame.render_widget(msg.clone(), *chunk);
        }

        let position = self.scroll.min(total_height);
        let mut state = ScrollbarState::new(total_height).position(position);
        frame.render_stateful_widget(
            Scrollbar::new(ScrollbarOrientation::VerticalRight),
            rail,
            &mut state,
        );
    }
}
