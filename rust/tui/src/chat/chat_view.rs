use ratatui::Frame;

use crate::chat::{chat_history::ChatHistory, message::Message};

#[derive(Debug, Clone, Default)]
pub struct ChatView {
    history: ChatHistory,
}

impl ChatView {
    pub fn new(history: impl IntoIterator<Item = Message>) -> Self {
        Self {
            history: ChatHistory::new(history),
        }
    }

    /// Render the view into the frame, stacking bubbles top-down and
    /// drawing a scrollbar in the 1-wide right rail.
    pub fn render(&self, frame: &mut Frame) {
        self.history.render(frame);
    }
}
