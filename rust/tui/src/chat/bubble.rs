use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::Style,
    text::Line,
    widgets::{Block, Padding, Paragraph, Widget},
};

use crate::chat::wrap_lines::{truncate, wrap_lines};

fn eval_pct(value: u16, percentage: u16) -> u16 {
    (value * percentage).saturating_div(100)
}

pub trait Bubble {
    fn get_width(&self) -> u16;
    fn get_height(&self) -> u16;
    fn render(&self, area: Rect, buf: &mut Buffer);
}

/// Ready-to-render message
#[derive(Debug, Clone)]
pub struct ChatBubble {
    lines: Vec<Line<'static>>,
    style: Style,
    alignment: Alignment,
    flex: Flex,
}

mod chat {
    pub(super) const WIDTH_PERCENTAGE: u16 = 60;
    pub(super) const HORIZONTAL_PADDING: u16 = 3;
    pub(super) const VERTICAL_PADDING: u16 = 1;
}

impl ChatBubble {
    /// `width` is that of the container in which the bubble resides.
    pub fn new(
        text: impl Into<String>,
        width: u16,
        style: Style,
        alignment: Alignment,
        flex: Flex,
    ) -> Self {
        let max_width = eval_pct(width - 2 * chat::HORIZONTAL_PADDING, chat::WIDTH_PERCENTAGE);
        Self {
            lines: wrap_lines(&text.into(), max_width),
            style,
            alignment,
            flex,
        }
    }
}

impl Bubble for ChatBubble {
    fn get_width(&self) -> u16 {
        self.lines.iter().map(Line::width).max().unwrap_or_default() as u16
            + chat::HORIZONTAL_PADDING * 2
    }

    fn get_height(&self) -> u16 {
        self.lines.len() as u16 + chat::VERTICAL_PADDING * 2
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(self.flex)
            .areas(area);

        let block = Block::new()
            .padding(Padding::new(
                chat::HORIZONTAL_PADDING,
                chat::HORIZONTAL_PADDING,
                chat::VERTICAL_PADDING,
                chat::VERTICAL_PADDING,
            ))
            .style(self.style);

        let paragraph = Paragraph::new(self.lines.clone())
            .alignment(self.alignment)
            .block(block);

        paragraph.render(content, buf);
    }
}

pub struct InfoPart {
    pub text: String,
    pub style: Style,
}

pub struct InfoBubble {
    title: InfoPart,
    body: Option<InfoPart>,
}

mod info {
    pub(super) const WIDTH_PERCENTAGE: u16 = 50;
    pub(super) const MAX_WIDTH: u16 = 60;
    pub(super) const MAX_TITLE_WIDTH: u16 = 40;
    pub(super) const MIN_BODY_WIDTH: u16 = 20;
    pub(super) const HORIZONTAL_PADDING: u16 = 1;
    pub(super) const TRUNCATION_SUFFIX: &str = " ...";
}

impl InfoBubble {
    pub fn new(title: InfoPart, body: Option<InfoPart>, width: u16) -> Self {
        let max_width = eval_pct(width, info::WIDTH_PERCENTAGE).min(info::MAX_WIDTH);
        let requested_title_width = title.text.len() as u16;
        if let Some(_) = &body {
            todo!();
        } else {
            let title_width = requested_title_width
                .min(info::MAX_TITLE_WIDTH - 2 * info::HORIZONTAL_PADDING)
                .min(max_width - 2 * info::HORIZONTAL_PADDING);
            Self {
                title: InfoPart {
                    text: truncate(&title.text, title_width, Some(info::TRUNCATION_SUFFIX)),
                    style: title.style,
                },
                body,
            }
        }
    }
}

impl Bubble for InfoBubble {
    fn get_width(&self) -> u16 {
        let title_width = self.title.text.len() as u16 + 2 * info::HORIZONTAL_PADDING;
        let body_width = if let Some(body) = &self.body {
            body.text.len() as u16 + 2 * info::HORIZONTAL_PADDING
        } else {
            0
        };
        title_width.max(body_width)
    }

    fn get_height(&self) -> u16 {
        1
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(Flex::Start)
            .areas(area);

        let block = Block::new()
            .padding(Padding::new(
                info::HORIZONTAL_PADDING,
                info::HORIZONTAL_PADDING,
                0,
                0,
            ))
            .style(self.title.style);

        let paragraph = Paragraph::new(self.title.text.clone())
            .alignment(Alignment::Left)
            .block(block);

        paragraph.render(content, buf);
    }
}
