use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    widgets::{Block, Padding, Paragraph, Widget},
};

#[derive(Debug, Clone)]
pub struct Message {
    pub content: MessageContent,
}

/// A single chat message.
#[derive(Debug, Clone)]
pub enum MessageContent {
    AssistantResponse(String),
    UserRequest(String),
}

impl Message {
    /// Text payload of the message.
    pub(crate) fn text(&self) -> &str {
        match &self.content {
            MessageContent::AssistantResponse(s) | MessageContent::UserRequest(s) => s,
        }
    }

    /// Height in rows of the bordered bubble when rendered at `width`.
    ///
    /// Accounts for the top/bottom borders plus horizontal chrome
    /// (borders + horizontal padding), wrapping logical lines to fit.
    pub(crate) fn height(&self, width: u16) -> u16 {
        // Bordered block (1 cell each side) + horizontal padding of 2 each side.
        let inner = usize::from(width.saturating_sub(6)).max(1);
        let rows: usize = self
            .text()
            .split('\n')
            .map(|line| {
                let cells = line.chars().count().max(1);
                cells.div_ceil(inner).max(1)
            })
            .sum();
        // Top + bottom borders.
        u16::try_from(rows.saturating_add(2)).unwrap_or(u16::MAX)
    }
}

impl Widget for Message {
    fn render(self, area: Rect, buf: &mut Buffer) {
        match &self.content {
            MessageContent::AssistantResponse(s) | MessageContent::UserRequest(s) => {
                struct Props {
                    bg: Color,
                    fg: Color,
                    alignment: Alignment,
                    flex: Flex,
                }

                let props = match &self.content {
                    MessageContent::AssistantResponse(_) => Props {
                        bg: Color::Blue,
                        fg: Color::White,
                        alignment: Alignment::Left,
                        flex: Flex::Start,
                    },
                    MessageContent::UserRequest(_) => Props {
                        bg: Color::Gray,
                        fg: Color::Black,
                        alignment: Alignment::Right,
                        flex: Flex::End,
                    },
                };

                let layout = Layout::horizontal([Constraint::Percentage(60)])
                    .flex(props.flex)
                    .horizontal_margin(3);
                let [content] = layout.areas(area);

                let block = Block::new()
                    .padding(Padding::new(2, 2, 1, 1))
                    .style(Style::new().bg(props.bg));

                let paragraph = Paragraph::new(s.clone())
                    .alignment(props.alignment)
                    .style(Style::new().fg(props.fg))
                    .block(block);

                paragraph.render(content, buf);
            }
        }
    }
}
