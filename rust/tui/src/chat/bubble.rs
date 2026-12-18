use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::{Block, Padding, Paragraph, Widget},
};

use crate::chat::card::{CardReviewPhase, CardReviewState, Rating};
use crate::chat::wrap_lines::{
    debug_assert_uniform, divider_line, line_width, max_line_width, pad_line_to_width,
    truncate_line, uniform_lines, wrap_text,
};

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
        text: impl Into<Text<'static>>,
        width: u16,
        style: Style,
        alignment: Alignment,
        flex: Flex,
    ) -> Self {
        let max_width = eval_pct(width - 2 * chat::HORIZONTAL_PADDING, chat::WIDTH_PERCENTAGE);
        // `uniform_lines` pads every row to the widest row, so short
        // wrapped rows cannot leave stale glyphs behind.
        let lines = uniform_lines(wrap_text(&text.into(), max_width));
        Self {
            lines,
            style,
            alignment,
            flex,
        }
    }
}

impl Bubble for ChatBubble {
    fn get_width(&self) -> u16 {
        max_line_width(&self.lines) + chat::HORIZONTAL_PADDING * 2
    }

    fn get_height(&self) -> u16 {
        self.lines.len() as u16 + chat::VERTICAL_PADDING * 2
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        debug_assert_uniform(&self.lines);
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
    pub line: Line<'static>,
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
        let requested_title_width = line_width(&title.line);
        if let Some(_) = &body {
            todo!();
        } else {
            let title_width = requested_title_width
                .min(info::MAX_TITLE_WIDTH - 2 * info::HORIZONTAL_PADDING)
                .min(max_width - 2 * info::HORIZONTAL_PADDING);
            let mut line = truncate_line(&title.line, title_width, Some(info::TRUNCATION_SUFFIX));
            pad_line_to_width(&mut line, title_width);
            Self {
                title: InfoPart {
                    line,
                    style: title.style,
                },
                body,
            }
        }
    }
}

impl Bubble for InfoBubble {
    fn get_width(&self) -> u16 {
        let title_width = line_width(&self.title.line) + 2 * info::HORIZONTAL_PADDING;
        let body_width = if let Some(body) = &self.body {
            line_width(&body.line) + 2 * info::HORIZONTAL_PADDING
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

        let paragraph = Paragraph::new(self.title.line.clone())
            .alignment(Alignment::Left)
            .block(block);

        paragraph.render(content, buf);
    }
}

/// Snapshot renderer over `CardReviewState`.
///
/// `Prompting` shows the front only; `Revealed`/`Graded` show front + back.
/// Centered on a muted dark-gray card to signal a system prompt, distinct
/// from the blue assistant and gray user bubbles.
#[derive(Debug, Clone)]
pub struct CardBubble {
    lines: Vec<Line<'static>>,
    style: Style,
}

mod card_bubble {
    use super::*;
    pub(super) const WIDTH_PERCENTAGE: u16 = 60;
    pub(super) const HORIZONTAL_PADDING: u16 = 3;
    pub(super) const VERTICAL_PADDING: u16 = 1;
    pub(super) const FRONT_LABEL: &str = "Question";
    pub(super) const BACK_LABEL: &str = "Answer";
    pub(super) fn base_style() -> Style {
        Style::new().bg(Color::DarkGray).fg(Color::White)
    }
    pub(super) fn label_style() -> Style {
        Style::new().fg(Color::Gray).italic()
    }
    pub(super) fn front_style() -> Style {
        Style::new().fg(Color::White).bold()
    }
    pub(super) fn divider_style() -> Style {
        Style::new().fg(Color::Gray)
    }
}

fn build_label_line(label: &str) -> Line<'static> {
    Line::from(Span::styled(
        label.to_string(),
        card_bubble::label_style(),
    ))
}

fn apply_front_style(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| line.patch_style(card_bubble::front_style()))
        .collect()
}

fn pick_rating_color(rating: Rating) -> Color {
    if matches!(rating, Rating::Again) {
        Color::LightRed
    } else if matches!(rating, Rating::Hard) {
        Color::LightYellow
    } else if matches!(rating, Rating::Good) {
        Color::LightGreen
    } else {
        Color::LightCyan
    }
}

fn build_rating_line(rating: Rating) -> Line<'static> {
    Line::from(vec![
        Span::styled("Rating: ".to_string(), card_bubble::label_style()),
        Span::styled(
            render_rating(rating).to_string(),
            Style::new().fg(pick_rating_color(rating)).bold(),
        ),
    ])
}

impl CardBubble {
    /// `width` is that of the container in which the bubble resides.
    pub fn new(state: &CardReviewState, width: u16) -> Self {
        let max_width =
            eval_pct(width - 2 * card_bubble::HORIZONTAL_PADDING, card_bubble::WIDTH_PERCENTAGE);
        let mut lines = vec![build_label_line(card_bubble::FRONT_LABEL)];
        lines.extend(apply_front_style(wrap_text(&state.card.front, max_width)));
        match &state.phase {
            CardReviewPhase::Prompting => {}
            CardReviewPhase::Revealed => {
                lines.push(divider_line(max_width, card_bubble::divider_style()));
                lines.push(build_label_line(card_bubble::BACK_LABEL));
                lines.extend(wrap_text(&state.card.back, max_width));
            }
            CardReviewPhase::Graded(rating) => {
                lines.push(divider_line(max_width, card_bubble::divider_style()));
                lines.push(build_label_line(card_bubble::BACK_LABEL));
                lines.extend(wrap_text(&state.card.back, max_width));
                lines.push(divider_line(max_width, card_bubble::divider_style()));
                lines.push(build_rating_line(*rating));
            }
        }
        // `uniform_lines` pads short rows (labels, rating) out to the
        // divider width, so every row overwrites all of its cells.
        let lines = uniform_lines(lines);
        Self {
            lines,
            style: card_bubble::base_style(),
        }
    }
}

fn render_rating(rating: Rating) -> &'static str {
    if matches!(rating, Rating::Again) {
        "Again"
    } else if matches!(rating, Rating::Hard) {
        "Hard"
    } else if matches!(rating, Rating::Good) {
        "Good"
    } else {
        "Easy"
    }
}

impl Bubble for CardBubble {
    fn get_width(&self) -> u16 {
        max_line_width(&self.lines) + card_bubble::HORIZONTAL_PADDING * 2
    }

    fn get_height(&self) -> u16 {
        self.lines.len() as u16 + card_bubble::VERTICAL_PADDING * 2
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        debug_assert_uniform(&self.lines);
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(Flex::Center)
            .areas(area);

        let block = Block::new()
            .padding(Padding::new(
                card_bubble::HORIZONTAL_PADDING,
                card_bubble::HORIZONTAL_PADDING,
                card_bubble::VERTICAL_PADDING,
                card_bubble::VERTICAL_PADDING,
            ))
            .style(self.style);

        let paragraph = Paragraph::new(self.lines.clone())
            .alignment(Alignment::Center)
            .block(block);

        paragraph.render(content, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::card::Card;
    use crate::chat::wrap_lines::line_width;
    use ratatui::text::Text;

    #[test]
    fn prompting_shows_front_only() {
        let state = CardReviewState {
            card: Card {
                id: "1".to_string(),
                front: Text::from("front text"),
                back: Text::from("back text"),
            },
            phase: CardReviewPhase::Prompting,
        };
        let prompting = CardBubble::new(&state, 100);
        let prompting_text = prompting
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(prompting_text.contains("front text"));
        assert!(!prompting_text.contains("back text"));
        let prompting_height = prompting.get_height();
        let revealed = CardReviewState {
            phase: CardReviewPhase::Revealed,
            ..state
        };
        let revealed_height = CardBubble::new(&revealed, 100).get_height();
        assert_eq!(prompting_height, 2 + card_bubble::VERTICAL_PADDING * 2);
        assert!(revealed_height > prompting_height);
    }

    #[test]
    fn tamil_front_and_rating_share_one_width() {
        let state = CardReviewState {
            card: Card {
                id: "1".to_string(),
                front: Text::from("நன்றி · nanri"),
                back: Text::from("thank you"),
            },
            phase: CardReviewPhase::Graded(Rating::Easy),
        };
        let bubble = CardBubble::new(&state, 100);
        let text = bubble
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("நன்றி · nanri"));
        assert!(text.contains("Rating: Easy"));
        // Every row overwrites all of its cells, so short rows like the
        // rating line cannot leave trailing fragments behind.
        let widths = bubble
            .lines
            .iter()
            .map(Line::width)
            .collect::<Vec<_>>();
        assert!(widths.iter().all(|width| *width == widths[0]));
    }

    #[test]
    fn all_bubbles_emit_uniform_width_rows() {
        // Structural guard: constructors pad, so no bubble can emit a
        // ragged row even when Tamil combining marks or short labels
        // make raw char counts diverge from visible cells.
        let chat = ChatBubble::new(
            "hi there this is a longer Tamil நன்றி test case here",
            40,
            Style::new(),
            Alignment::Left,
            Flex::Start,
        );
        assert!(chat.lines.len() > 1);
        let chat_width = line_width(&chat.lines[0]);
        assert!(chat.lines.iter().map(line_width).all(|w| w == chat_width));

        let state = CardReviewState {
            card: Card {
                id: "1".to_string(),
                front: Text::from("நன்றி · nanri"),
                back: Text::from("thank you"),
            },
            phase: CardReviewPhase::Graded(Rating::Easy),
        };
        let card = CardBubble::new(&state, 100);
        let card_width = line_width(&card.lines[0]);
        assert!(card.lines.iter().map(line_width).all(|w| w == card_width));

        let info = InfoBubble::new(
            InfoPart {
                line: Line::from("நன்றி · nanri"),
                style: Style::new(),
            },
            None,
            100,
        );
        assert_eq!(line_width(&info.title.line) + 2, info.get_width());
    }
}
