use itertools::Itertools as _;
use ratatui::{
    layout::{Constraint, Flex, Layout, Rect},
    Frame,
};

use crate::chat::{
    bubble::Bubble,
    message::{Message, MessageContent::UserRequest},
};
use ratatui::text::Line;

#[derive(Debug, Clone, Default)]
pub struct ChatHistory {
    messages: Vec<Message>,
}

impl ChatHistory {
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        Self {
            messages: messages.into_iter().collect_vec(),
        }
    }

    pub fn submit_user_message(&mut self, lines: Vec<Line<'static>>) {
        self.messages.push(Message {
            content: UserRequest(lines),
        })
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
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
