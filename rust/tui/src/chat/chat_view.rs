use ratatui::{
    buffer::Buffer,
    layout::{Constraint, Layout, Rect},
    widgets::Widget,
};

use crate::chat::message::Message;

/// Top-level chat view: renders a message list, one bordered bubble each.
///
/// Assistant messages render left-aligned in a rounded block titled "AI".
#[derive(Debug, Clone, Default)]
pub struct ChatView {
    messages: Vec<Message>,
}

impl ChatView {
    /// Build a view over the given messages.
    pub fn new(messages: Vec<Message>) -> Self {
        Self { messages }
    }

    /// View the messages.
    pub fn messages(&self) -> &[Message] {
        &self.messages
    }
}

impl Widget for ChatView {
    fn render(self, area: Rect, buf: &mut Buffer) {
        (&self).render(area, buf);
    }
}

impl Widget for &ChatView {
    fn render(self, area: Rect, buf: &mut Buffer) {
        for msg in &self.messages {
            msg.render(area, buf);
        }
    }
}
