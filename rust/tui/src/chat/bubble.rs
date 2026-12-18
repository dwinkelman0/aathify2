use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::Style,
    text::Line,
    widgets::{Block, Padding, Paragraph, Widget},
};

pub trait Bubble {
    fn get_width(&self) -> u16;
    fn get_height(&self) -> u16;
    fn render(&self, area: Rect, buf: &mut Buffer);
}

/// Ready-to-render message
#[derive(Debug, Clone)]
pub struct ChatBubble {
    pub lines: Vec<Line<'static>>,
    pub style: Style,
    pub alignment: Alignment,
    pub flex: Flex,
}

mod chat {
    pub(super) const HORIZONTAL_PADDING: u16 = 3;
    pub(super) const VERTICAL_PADDING: u16 = 1;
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
