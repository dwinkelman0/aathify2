use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::Line,
    widgets::{Block, Padding, Paragraph, Widget},
};

/// Ready-to-render message
#[derive(Debug, Clone)]
pub struct Bubble {
    pub lines: Vec<Line<'static>>,
    pub bg: Color,
    pub fg: Color,
    pub alignment: Alignment,
    pub flex: Flex,
}

const HORIZONTAL_PADDING: u16 = 3;
const VERTICAL_PADDING: u16 = 1;

impl Bubble {
    pub fn get_width(&self) -> u16 {
        self.lines.iter().map(Line::width).max().unwrap_or_default() as u16 + HORIZONTAL_PADDING * 2
    }

    pub fn get_height(&self) -> u16 {
        self.lines.len() as u16 + VERTICAL_PADDING * 2
    }
}

impl Widget for Bubble {
    fn render(self, area: Rect, buf: &mut Buffer) {
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(self.flex)
            .areas(area);

        let block = Block::new()
            .padding(Padding::new(
                HORIZONTAL_PADDING,
                HORIZONTAL_PADDING,
                VERTICAL_PADDING,
                VERTICAL_PADDING,
            ))
            .style(Style::new().bg(self.bg));

        let paragraph = Paragraph::new(self.lines)
            .alignment(self.alignment)
            .style(Style::new().fg(self.fg))
            .block(block);

        paragraph.render(content, buf);
    }
}
