use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, ModifierKeyCode, MouseEventKind};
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

    pub fn handle_key(&mut self, event: Event) {
        match event {
            Event::Key(key) => match key.code {
                KeyCode::Enter => {
                    let lines = self.input.take();
                    if !lines.iter().all(|line| line.to_string().trim().is_empty()) {
                        self.history.submit_user_message(lines);
                    }
                }
                // Fixed-step scrollback: this handler never sees the viewport
                // height, so a full-viewport page isn't measurable here.
                // PageUp/PageDown move a fixed 5 messages; the history snaps
                // back to the tail once scrolling reaches the newest message.
                // Up/Down/Left/Right fall through to the input so the textarea
                // keeps cursor movement; history scrolling is on the wheel.
                KeyCode::PageUp => self.history.scroll_up(5),
                KeyCode::PageDown => self.history.scroll_down(5),
                KeyCode::Modifier(m) => match m {
                    ModifierKeyCode::LeftShift | ModifierKeyCode::RightShift => self
                        .input
                        .handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty())),
                    _ => todo!(),
                },
                _ => self.input.handle_key(key),
            },
            Event::Mouse(mouse) => match mouse.kind {
                MouseEventKind::ScrollUp => self.history.scroll_up(1),
                MouseEventKind::ScrollDown => self.history.scroll_down(1),
                _ => {}
            },
            _ => {}
        }
    }

    pub fn render(&mut self, frame: &mut Frame) {
        let [history_area, input_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(frame.area());
        self.history.render(frame, history_area);
        self.input.render(frame, input_area);
    }
}
