use std::{cell::Cell, ops::Range};

use itertools::Itertools as _;
use ratatui::{
    layout::{Constraint, Flex, Layout, Rect},
    text::Line,
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::chat::message::Message;

/// Gap between adjacent bubbles, in lines. Must match the `spacing` used in `render`.
const BUBBLE_SPACING: u16 = 1;

/// Message-anchored scroll position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScrollState {
    /// Pinned to the newest message; the tail window fills newest-first.
    #[default]
    Bottom,

    /// Unresolved scroll up from Bottom
    UpFromBottom(usize),

    /// Pin the Nth message to the top of the screen, and cascade from there.
    Focused(usize),
}

#[derive(Debug, Clone, Default)]
pub struct ChatHistory {
    messages: Vec<Message>,
    scroll: ScrollState,
}

impl ChatHistory {
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        Self {
            messages: messages.into_iter().collect_vec(),
            scroll: ScrollState::Bottom,
        }
    }

    pub fn submit_user_message(&mut self, lines: Vec<Line<'static>>) {
        self.messages.push(Message::new_user(lines));
        self.scroll_to_bottom();
    }

    pub fn push_assistant_message(&mut self, text: String) {
        self.messages.push(Message::new_assistant(text));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.scroll = ScrollState::Bottom;
    }

    fn fill_height<'m>(&self, iter: impl Iterator<Item = &'m Message>, rect: Rect) -> usize {
        let mut height = 0;
        let mut count = 0;
        for message in iter {
            let bubble_height = message.bubble_for(rect.width).get_height();
            if height + bubble_height + BUBBLE_SPACING > rect.height {
                break;
            }
            height += bubble_height + BUBBLE_SPACING;
            count += 1;
        }
        count
    }

    /// Resolve the scroll state based on the current scroll position and the available rectangle.
    /// Placeholder states (e.g., `ScrollState::UpFromBottom(above)`) are resolved and updated.
    fn get_bubble_range(&mut self, scroll_state: ScrollState, rect: Rect) -> Range<usize> {
        match self.scroll {
            ScrollState::Bottom => 0..self.fill_height(self.messages.iter(), rect),
            ScrollState::UpFromBottom(above) => {
                let bottom_range = self.get_bubble_range(ScrollState::Bottom, rect);
                self.scroll = ScrollState::Focused(bottom_range.end + above);
                self.get_bubble_range(self.scroll, rect)
            }
            ScrollState::Focused(current_last) => {
                let n = self.fill_height(self.messages.iter().skip(current_last).rev(), rect);
                if n >= current_last {
                    self.scroll = ScrollState::Bottom;
                    self.get_bubble_range(self.scroll, rect)
                } else {
                    (current_last - n)..current_last
                }
            }
        }
    }

    pub fn scroll_up(&mut self, n: usize) {
        match self.scroll {
            ScrollState::Bottom => {
                self.scroll = ScrollState::UpFromBottom(n);
            }
            ScrollState::UpFromBottom(above) => {
                self.scroll = ScrollState::UpFromBottom(above + n);
            }
            ScrollState::Focused(current_last) => {
                self.scroll = ScrollState::Focused((current_last + n).min(self.messages.len() - 1));
            }
        }
    }

    pub fn scroll_down(&mut self, n: usize) {
        match self.scroll {
            ScrollState::Bottom => {}
            ScrollState::UpFromBottom(above) => {
                if above <= n {
                    self.scroll = ScrollState::Bottom;
                } else {
                    self.scroll = ScrollState::UpFromBottom(above - n);
                }
            }
            ScrollState::Focused(current_last) => {
                if current_last <= n {
                    self.scroll = ScrollState::Bottom;
                } else {
                    self.scroll = ScrollState::Focused(current_last - n);
                }
            }
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        todo!();
    }
}
