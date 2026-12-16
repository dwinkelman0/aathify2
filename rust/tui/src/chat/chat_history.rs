use itertools::Itertools as _;
use ratatui::{
    layout::{Constraint, Flex, Layout, Rect},
    text::Line,
    widgets::{Scrollbar, ScrollbarOrientation, ScrollbarState},
    Frame,
};

use crate::chat::{
    bubble::Bubble,
    message::{Message, MessageContent},
};

/// Gap between adjacent bubbles, in lines. Must match the `spacing` used in `render`.
const BUBBLE_SPACING: usize = 1;
/// Top/bottom margin reserved by the history layout, in lines.
const VERTICAL_MARGIN: usize = 1;

#[derive(Debug, Clone, Default)]
pub struct ChatHistory {
    messages: Vec<Message>,
    /// Lines scrolled up from the tail. `0` means pinned to the newest message.
    scroll: usize,
}

impl ChatHistory {
    pub fn new(messages: impl IntoIterator<Item = Message>) -> Self {
        Self {
            messages: messages.into_iter().collect_vec(),
            scroll: 0,
        }
    }

    pub fn submit_user_message(&mut self, lines: Vec<Line<'static>>) {
        self.messages.push(Message {
            content: MessageContent::UserRequest(lines),
        });
        // Follow the tail: a new message re-pins the view to the newest.
        self.scroll = 0;
    }

    pub fn push_assistant_message(&mut self, text: String) {
        self.messages.push(Message {
            content: MessageContent::AssistantResponse(text),
        });
        // Follow the tail: a new message re-pins the view to the newest.
        self.scroll = 0;
    }

    /// Scroll up (toward older messages) by `n` lines.
    ///
    /// The upper bound depends on the viewport height, which is only known at
    /// render time, so the effective offset is clamped in `render`.
    pub fn scroll_up(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_add(n);
    }

    /// Scroll down (toward newer messages) by `n` lines, clamped at the tail.
    pub fn scroll_down(&mut self, n: usize) {
        self.scroll = self.scroll.saturating_sub(n);
    }

    /// Current scroll offset in lines (`0` = pinned to the newest message).
    pub fn scroll_offset(&self) -> usize {
        self.scroll
    }

    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let [content, gutter] =
            Layout::horizontal([Constraint::Min(0), Constraint::Length(1)]).areas(area);

        let bubbles = self
            .messages
            .iter()
            .map(|msg| msg.as_bubble(content.width))
            .collect_vec();
        let heights: Vec<usize> = bubbles
            .iter()
            .map(|bubble| bubble.get_height() as usize)
            .collect_vec();

        // Lines available for bubbles after the top/bottom margins; total
        // content lines including one spacing line between adjacent bubbles.
        let viewport = (content.height as usize).saturating_sub(VERTICAL_MARGIN * 2);
        let total =
            heights.iter().sum::<usize>() + BUBBLE_SPACING * heights.len().saturating_sub(1);

        // Clamp the stored offset against the real viewport: `0..=max_scroll`.
        let scroll = self.scroll.min(total.saturating_sub(viewport));
        // Line window currently in view: `[window_start, window_end)`.
        let window_end = total.saturating_sub(scroll);
        let window_start = window_end.saturating_sub(viewport);

        // Greedy bubble-granular fill so the laid-out bubbles always fit the
        // viewport (only visible bubbles get constraints). Pinned to the tail
        // we fill newest-first and bottom-anchor; scrolled up we fill
        // oldest-first from the window start and top-anchor. A window edge may
        // cut a bubble mid-way; the cut bubble is then shown whole, which can
        // shift the visible set by one bubble versus the exact line window —
        // acceptable for bubble-granular scrolling.
        let mut visible: Vec<usize> = Vec::new();
        if scroll == 0 {
            let mut used = 0usize;
            for (i, height) in heights.iter().enumerate().rev() {
                let need = *height
                    + if visible.is_empty() {
                        0
                    } else {
                        BUBBLE_SPACING
                    };
                if used + need > viewport {
                    break;
                }
                used += need;
                visible.push(i);
            }
            visible.reverse();
        } else {
            // Line offset of each bubble start, including inter-bubble spacing.
            let mut offset = 0usize;
            let mut used = 0usize;
            for (i, height) in heights.iter().enumerate() {
                let start = offset;
                let end = start + *height;
                offset = end + BUBBLE_SPACING;
                if end <= window_start {
                    continue; // entirely above the window
                }
                if start >= window_end {
                    break; // entirely below the window
                }
                let need = *height
                    + if visible.is_empty() {
                        0
                    } else {
                        BUBBLE_SPACING
                    };
                if used + need > viewport {
                    break;
                }
                used += need;
                visible.push(i);
            }
        }

        if !visible.is_empty() {
            // `Bubble` is not `Clone`, so move the visible ones out by index.
            let mut bubbles: Vec<Option<Bubble>> = bubbles.into_iter().map(Some).collect_vec();
            let rows = Layout::vertical(
                visible
                    .iter()
                    .map(|&i| Constraint::Length(heights[i] as u16)),
            )
            .flex(if scroll == 0 { Flex::End } else { Flex::Start })
            .spacing(BUBBLE_SPACING as u16)
            .vertical_margin(VERTICAL_MARGIN as u16)
            .horizontal_margin(3)
            .split(content);

            for (row, i) in (*rows).iter().zip(visible) {
                if let Some(bubble) = bubbles[i].take() {
                    frame.render_widget(bubble, *row);
                }
            }
        }

        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight);
        let mut scrollbar_state = ScrollbarState::new(total)
            .position(window_start)
            .viewport_content_length(viewport);
        frame.render_stateful_widget(scrollbar, gutter, &mut scrollbar_state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn assistant(text: &str) -> Message {
        Message {
            content: MessageContent::AssistantResponse(text.to_owned()),
        }
    }

    fn many_messages(n: usize) -> Vec<Message> {
        (0..n).map(|i| assistant(&format!("msg-{i:02}"))).collect()
    }

    fn rendered_text(history: &ChatHistory, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal
            .draw(|frame| history.render(frame, frame.area()))
            .expect("draw history");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn tail_pins_to_newest_and_culls_oldest() {
        let history = ChatHistory::new(many_messages(20));
        let text = rendered_text(&history, 80, 20);
        assert!(text.contains("msg-19"), "newest visible at tail");
        assert!(!text.contains("msg-00"), "oldest culled at tail");
    }

    #[test]
    fn scrollback_reveals_older_messages_and_returns_to_tail() {
        let mut history = ChatHistory::new(many_messages(20));

        history.scroll_up(1000);
        let text = rendered_text(&history, 80, 20);
        assert!(text.contains("msg-00"), "oldest visible after scrolling up");
        assert!(!text.contains("msg-19"), "newest hidden after scrolling up");

        history.scroll_down(1000);
        assert_eq!(
            history.scroll_offset(),
            0,
            "scrolling down clamps at the tail"
        );
        let text = rendered_text(&history, 80, 20);
        assert!(
            text.contains("msg-19"),
            "newest visible after scrolling back down"
        );
        assert!(!text.contains("msg-00"), "oldest culled again at tail");
    }

    #[test]
    fn new_messages_follow_the_tail() {
        let mut history = ChatHistory::new(many_messages(20));
        history.scroll_up(1000);
        assert_ne!(history.scroll_offset(), 0);

        history.push_assistant_message("msg-20".to_owned());
        assert_eq!(
            history.scroll_offset(),
            0,
            "assistant message resets scroll"
        );
        let text = rendered_text(&history, 80, 20);
        assert!(text.contains("msg-20"), "newest visible after reset");

        history.scroll_up(1000);
        history.submit_user_message(vec![Line::from("hello")]);
        assert_eq!(history.scroll_offset(), 0, "user message resets scroll");
    }

    #[test]
    fn scroll_down_clamps_at_zero() {
        let mut history = ChatHistory::new(many_messages(3));
        history.scroll_down(10);
        assert_eq!(history.scroll_offset(), 0);
    }
}
