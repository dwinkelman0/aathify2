use std::{cell::RefCell, collections::HashMap};

use ratatui::{
    layout::{Alignment, Constraint, Direction, Flex, Layout, Rect},
    style::{Color, Style},
    text::Line,
};

use crate::chat::{bubble::ChatBubble, wrap_lines::wrap_lines};

#[derive(Debug, Clone)]
pub struct Message {
    pub content: MessageContent,
    /// Bubble cache keyed by bubble content width.
    ///
    /// Wrapping (`wrap_lines`) runs at bubble construction, and history
    /// re-renders every message on each frame, so without this cache every
    /// render would re-wrap every message. Rendering borrows `&self`, hence
    /// the interior mutability. Widths seen in practice are few (terminal
    /// resizes), so no eviction is needed. Messages are append-only, so no
    /// invalidation is needed beyond the width key.
    bubble_cache: RefCell<HashMap<u16, ChatBubble>>,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
    UserRequest(Vec<Line<'static>>),
}

impl Message {
    pub fn new_assistant(text: String) -> Self {
        Self {
            content: MessageContent::AssistantResponse(text),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    pub fn new_user(lines: Vec<Line<'static>>) -> Self {
        Self {
            content: MessageContent::UserRequest(lines),
            bubble_cache: RefCell::new(HashMap::new()),
        }
    }

    /// Derive the bubble content width from the available render width.
    ///
    /// A pure function of `available_width`, so keying the cache on its
    /// result covers everything the wrap depends on while merging render
    /// widths that clamp to the same bubble (e.g. very wide terminals).
    fn bubble_width(available_width: u16) -> u16 {
        let layout = Layout::new(Direction::Horizontal, [Constraint::Percentage(60)]);
        let [content] = layout.areas(Rect::new(0, 0, available_width, 1));
        content.width.min(100)
    }

    fn build_bubble(&self, width: u16) -> ChatBubble {
        match &self.content {
            MessageContent::AssistantResponse(s) => ChatBubble {
                lines: wrap_lines(s, width),
                style: Style::new().bg(Color::Blue).fg(Color::White),
                alignment: Alignment::Left,
                flex: Flex::Start,
            },
            MessageContent::UserRequest(lines) => ChatBubble {
                lines: lines
                    .iter()
                    .flat_map(|line| wrap_lines(&line.to_string(), width))
                    .collect(),
                style: Style::new().bg(Color::Gray).fg(Color::Black),
                alignment: Alignment::Right,
                flex: Flex::End,
            },
        }
    }

    /// Wrapped bubble for `available_width`, computed at most once per width.
    ///
    /// Repeat calls at an already-seen width return a clone of the cached
    /// bubble without re-running the wrap.
    pub fn bubble_for(&self, available_width: u16) -> ChatBubble {
        let width = Self::bubble_width(available_width);
        if let Some(cached) = self.bubble_cache.borrow().get(&width) {
            return cached.clone();
        }
        let bubble = self.build_bubble(width);
        self.bubble_cache.borrow_mut().insert(width, bubble.clone());
        bubble
    }

    #[cfg(test)]
    pub(crate) fn cached_width_count(&self) -> usize {
        self.bubble_cache.borrow().len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered_lines(bubble: &ChatBubble) -> Vec<String> {
        bubble.lines.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn bubble_is_wrapped_at_most_once_per_width() {
        let msg = Message::new_assistant(
            "hello world foo bar baz qux quux corge grault garply".to_owned(),
        );
        let first = msg.bubble_for(80);
        let second = msg.bubble_for(80);
        assert_eq!(rendered_lines(&first), rendered_lines(&second));
        assert_eq!(msg.cached_width_count(), 1, "repeat width must hit cache");

        msg.bubble_for(40);
        assert_eq!(msg.cached_width_count(), 2, "new width wraps once more");

        msg.bubble_for(80);
        assert_eq!(
            msg.cached_width_count(),
            2,
            "returning to a seen width must hit cache"
        );
    }

    #[test]
    fn cached_bubble_matches_uncached_wrap_output() {
        let msg = Message::new_assistant("hello world foo".to_owned());
        let bubble = msg.bubble_for(200);
        let width = Message::bubble_width(200);
        assert_eq!(
            rendered_lines(&bubble),
            wrap_lines("hello world foo", width)
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            "cached wrap must match direct wrap output for the width"
        );
    }
}
