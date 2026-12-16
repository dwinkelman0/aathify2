use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, ModifierKeyCode};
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
            KeyCode::Enter => {
                let lines = self.input.take();
                if !lines.iter().all(|line| line.to_string().trim().is_empty()) {
                    self.history.submit_user_message(lines);
                }
            }
            KeyCode::Modifier(m) => match m {
                ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => self
                    .input
                    .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
                _ => todo!(),
            },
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
