use crossterm::event::{KeyCode, KeyEvent};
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

    pub fn handle_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.history.submit_user_message(self.input.take()),
            _ => self.input.handle_key(key),
        }
    }

    pub fn render(&self, frame: &mut Frame) {
        let [history_area, input_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(frame.area());
        self.history.render(frame, history_area);
        self.input.render(frame, input_area);
    }
}
