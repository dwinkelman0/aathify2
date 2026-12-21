use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear, Padding, Paragraph, Widget},
};

use crate::chat::card::{CardReviewPhase, CardReviewState, Rating};
use crate::chat::wrap_lines::{
    divider_line, line_width, max_line_width, pad_line_to_width, truncate_line, wrap_text,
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
        let mut lines = wrap_text(&text.into(), max_width);
        // Pad every row to the widest row so short rows overwrite stale cells.
        let content_width = max_line_width(&lines);
        for line in lines.iter_mut() {
            pad_line_to_width(line, content_width);
        }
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
/// The card box is centered in its container while content stays
/// left-aligned; every row is padded to one fixed width so consecutive cards
/// share a size and no stale cells survive.
#[derive(Debug, Clone)]
pub struct CardBubble {
    lines: Vec<Line<'static>>,
    /// Fixed content width shared by every card in a container.
    content_width: u16,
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

/// Single bold-white style for every front row (Latin-only demo).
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
        let front_label = build_label_line(card_bubble::FRONT_LABEL);
        let front_rows = apply_front_style(wrap_text(&state.card.front, max_width));
        let back_label = build_label_line(card_bubble::BACK_LABEL);
        let back_rows: Vec<Line<'static>> = match &state.phase {
            CardReviewPhase::Prompting => Vec::new(),
            CardReviewPhase::Revealed | CardReviewPhase::Graded(_) => {
                wrap_text(&state.card.back, max_width)
            }
        };
        let rating_row: Option<Line<'static>> = match &state.phase {
            CardReviewPhase::Graded(rating) => Some(build_rating_line(*rating)),
            _ => None,
        };
        // Fixed content width shared by every card for a given container.
        let divider = || divider_line(max_width, card_bubble::divider_style());
        let mut lines = vec![front_label];
        lines.extend(front_rows);
        if !back_rows.is_empty() {
            lines.push(divider());
            lines.push(back_label);
            lines.extend(back_rows);
        }
        if let Some(rating) = rating_row {
            lines.push(divider());
            lines.push(rating);
        }
        for line in lines.iter_mut() {
            pad_line_to_width(line, max_width);
        }
        Self {
            lines,
            content_width: max_width,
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

/// iMessage-style reply bubble for asking a question about a card.
///
/// Small quoted card context block on top (left gray bar + dimmed
/// single-line truncated front/back excerpt), then the question text below
/// in a chat-like body. Shrink-wraps its content up to the 60% container
/// cap; every row is padded to the content width so no stale cells survive.
#[derive(Debug, Clone)]
pub struct ReplyBubble {
    lines: Vec<Line<'static>>,
    content_width: u16,
    style: Style,
}

mod reply {
    use super::*;
    pub(super) const WIDTH_PERCENTAGE: u16 = 60;
    pub(super) const HORIZONTAL_PADDING: u16 = 3;
    pub(super) const VERTICAL_PADDING: u16 = 1;
    pub(super) const MIN_CONTENT_WIDTH: u16 = 10;
    pub(super) const BAR: &str = "┃ ";
    pub(super) const TRUNCATION_SUFFIX: &str = " ...";
    pub(super) fn base_style() -> Style {
        Style::new().bg(Color::Gray).fg(Color::Black)
    }
    pub(super) fn bar_style() -> Style {
        Style::new().fg(Color::DarkGray).bold()
    }
    pub(super) fn quote_style() -> Style {
        Style::new().fg(Color::DarkGray).italic()
    }
    pub(super) fn divider_style() -> Style {
        Style::new().fg(Color::DarkGray)
    }
}

fn single_line_excerpt(text: &Text<'_>, width: u16) -> Line<'static> {
    let joined = text
        .lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join(" / ");
    let raw = Line::from(joined).patch_style(reply::quote_style());
    truncate_line(&raw, width, Some(reply::TRUNCATION_SUFFIX))
}

fn build_quote_line(text: &Text<'_>, width: u16) -> Line<'static> {
    let bar = Span::styled(reply::BAR.to_string(), reply::bar_style());
    let mut excerpt = single_line_excerpt(text, width);
    let mut spans = vec![bar];
    spans.append(&mut excerpt.spans);
    Line::from(spans)
}

impl ReplyBubble {
    /// `width` is that of the container in which the bubble resides.
    ///
    /// Shrink-wraps: the box hugs the widest of the quoted excerpts and the
    /// wrapped question rows, capped at the 60% container share.
    pub fn new(
        card: &crate::chat::card::Card,
        question: &Text<'static>,
        width: u16,
    ) -> Self {
        let max_width =
            eval_pct(width - 2 * reply::HORIZONTAL_PADDING, reply::WIDTH_PERCENTAGE);
        let quote_width = max_width.saturating_sub(2);
        let quote_lines = vec![
            build_quote_line(&card.front, quote_width),
            build_quote_line(&card.back, quote_width),
        ];
        let question_rows = wrap_text(question, max_width);
        let mut measured: Vec<Line<'static>> = Vec::new();
        measured.extend(quote_lines.iter().cloned());
        measured.extend(question_rows.iter().cloned());
        let content_width = max_line_width(&measured)
            .max(reply::MIN_CONTENT_WIDTH)
            .min(max_width);
        let mut lines = quote_lines;
        lines.push(divider_line(content_width, reply::divider_style()));
        lines.extend(question_rows);
        for line in lines.iter_mut() {
            pad_line_to_width(line, content_width);
        }
        Self {
            lines,
            content_width,
            style: reply::base_style(),
        }
    }
}

impl Bubble for CardBubble {
    fn get_width(&self) -> u16 {
        self.content_width + card_bubble::HORIZONTAL_PADDING * 2
    }

    fn get_height(&self) -> u16 {
        self.lines.len() as u16 + card_bubble::VERTICAL_PADDING * 2
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        // Box centered in the container, content left-aligned inside it.
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(Flex::Center)
            .areas(area);

        // `Block` paints style but not symbols, so clear the box first and
        // let the padded rows repaint every cell.
        Clear.render(content, buf);

        let block = Block::new()
            .padding(Padding::new(
                card_bubble::HORIZONTAL_PADDING,
                card_bubble::HORIZONTAL_PADDING,
                card_bubble::VERTICAL_PADDING,
                card_bubble::VERTICAL_PADDING,
            ))
            .style(self.style);

        let paragraph = Paragraph::new(self.lines.clone())
            .alignment(Alignment::Left)
            .block(block);

        paragraph.render(content, buf);
    }
}

impl Bubble for ReplyBubble {
    fn get_width(&self) -> u16 {
        self.content_width + reply::HORIZONTAL_PADDING * 2
    }

    fn get_height(&self) -> u16 {
        self.lines.len() as u16 + reply::VERTICAL_PADDING * 2
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        // User-side bubble: pinned end, question right-aligned inside it.
        let [content] = Layout::horizontal([Constraint::Length(self.get_width())])
            .flex(Flex::End)
            .areas(area);

        // `Block` paints style but not symbols, so clear the box first and
        // let the padded rows repaint every cell.
        Clear.render(content, buf);

        let block = Block::new()
            .padding(Padding::new(
                reply::HORIZONTAL_PADDING,
                reply::HORIZONTAL_PADDING,
                reply::VERTICAL_PADDING,
                reply::VERTICAL_PADDING,
            ))
            .style(self.style);

        let paragraph = Paragraph::new(self.lines.clone())
            .alignment(Alignment::Right)
            .block(block);

        paragraph.render(content, buf);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::card::Card;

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
    fn different_cards_share_one_width() {
        let short = CardReviewState {
            card: Card {
                id: "1".to_string(),
                front: Text::from("nanri"),
                back: Text::from("thank you"),
            },
            phase: CardReviewPhase::Prompting,
        };
        let long = CardReviewState {
            card: Card {
                id: "2".to_string(),
                front: Text::from(
                    "a much longer front that wraps across several rows of the card bubble",
                ),
                back: Text::from("an equally long back that also wraps across rows"),
            },
            phase: CardReviewPhase::Graded(Rating::Good),
        };
        let short_bubble = CardBubble::new(&short, 100);
        let long_bubble = CardBubble::new(&long, 100);
        assert_eq!(short_bubble.get_width(), long_bubble.get_width());
        assert_eq!(short_bubble.content_width, long_bubble.content_width);
    }

    #[test]
    fn reply_quotes_card_and_question() {
        let card = Card {
            id: "1".to_string(),
            front: Text::from("hello"),
            back: Text::from("vannakkam"),
        };
        let bubble = ReplyBubble::new(&card, &Text::from("how do I pronounce this?"), 100);
        let text = bubble
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("hello"), "quote must reference card front");
        assert!(text.contains("vannakkam"), "quote must reference card back");
        assert!(text.contains("how do I pronounce this?"));
    }

}
