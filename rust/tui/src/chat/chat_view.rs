use ratatui::{
    layout::{Constraint, Layout},
    Frame,
};

use crate::chat::{chat_history::ChatHistory, chat_input::ChatInput, message::Message};

#[derive(Debug, Clone, Default)]
pub struct ChatView {
    history: ChatHistory,
    input: ChatInput,
}

impl ChatView {
    pub fn new(history: impl IntoIterator<Item = Message>) -> Self {
        Self {
            history: ChatHistory::new(history),
            input: Default::default(),
        }
    }

    /// Render the view into the frame, stacking bubbles top-down and
    /// drawing a scrollbar in the 1-wide right rail.
    pub fn render(&self, frame: &mut Frame) {
        let [history_area, input_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(frame.area());
        self.history.render(frame, history_area);
        self.input.render(frame, input_area);
    }
}
