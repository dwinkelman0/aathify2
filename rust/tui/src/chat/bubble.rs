use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear, Padding, Paragraph, Widget},
};

use crate::chat::card::{format_review_interval, next_review_color, CardReviewState, Rating};
use crate::chat::wrap_lines::{
    divider_line, line_width, max_line_width, pad_line_to_width, truncate_line, wrap_text,
};

/// Shared box geometry: chat, card, and reply bubbles all fill the same 60%
/// container share with the same padding, so one width rule covers all three.
const BUBBLE_WIDTH_PCT: u16 = 60;
const BUBBLE_H_PAD: u16 = 3;
const BUBBLE_V_PAD: u16 = 1;

fn eval_pct(value: u16, percentage: u16) -> u16 {
    (value * percentage).saturating_div(100)
}

/// Widest content row allowed for the standard 60% bubbles.
fn capped_content_width(container_width: u16) -> u16 {
    eval_pct(
        container_width.saturating_sub(2 * BUBBLE_H_PAD),
        BUBBLE_WIDTH_PCT,
    )
}

fn bubble_width(content_width: u16, h_pad: u16) -> u16 {
    content_width + h_pad * 2
}

fn bubble_height(row_count: usize, v_pad: u16) -> u16 {
    row_count as u16 + v_pad * 2
}

/// Every row must overwrite all of its cells, otherwise a short row leaves
/// stale glyphs from previous frames behind.
fn pad_rows_to_width(lines: &mut [Line<'static>], width: u16) {
    for line in lines.iter_mut() {
        pad_line_to_width(line, width);
    }
}

#[allow(clippy::too_many_arguments)]
fn render_bubble_box(
    area: Rect,
    buf: &mut Buffer,
    width: u16,
    flex: Flex,
    style: Style,
    h_pad: u16,
    v_pad: u16,
    lines: Vec<Line<'static>>,
    alignment: Alignment,
    clear_first: bool,
) {
    let [content] = Layout::horizontal([Constraint::Length(width)])
        .flex(flex)
        .areas(area);
    // `Block` paints style but not symbols, so boxes that must repaint every
    // cell clear first; the padded rows then overwrite the cleared cells.
    if clear_first {
        Clear.render(content, buf);
    }
    let block = Block::new()
        .padding(Padding::new(h_pad, h_pad, v_pad, v_pad))
        .style(style);
    let paragraph = Paragraph::new(lines).alignment(alignment).block(block);
    paragraph.render(content, buf);
}

pub trait Bubble {
    fn get_width(&self) -> u16;
    fn get_height(&self) -> u16;
    fn render(&self, area: Rect, buf: &mut Buffer);
}

#[derive(Debug, Clone)]
pub struct ChatBubble {
    lines: Vec<Line<'static>>,
    content_width: u16,
    style: Style,
    alignment: Alignment,
    flex: Flex,
}

mod assistant {
    use super::*;
    pub(super) fn style() -> Style {
        Style::new().bg(Color::Blue).fg(Color::White)
    }
    pub(super) const ALIGNMENT: Alignment = Alignment::Left;
    pub(super) const FLEX: Flex = Flex::Start;
}

mod user {
    use super::*;
    pub(super) fn style() -> Style {
        Style::new().bg(Color::Gray).fg(Color::Black)
    }
    pub(super) const ALIGNMENT: Alignment = Alignment::Right;
    pub(super) const FLEX: Flex = Flex::End;
}

impl ChatBubble {
    pub fn new_assistant(text: impl Into<Text<'static>>, width: u16) -> Self {
        Self::new(
            text,
            width,
            assistant::style(),
            assistant::ALIGNMENT,
            assistant::FLEX,
        )
    }

    pub fn new_user(lines: Vec<Line<'static>>, width: u16) -> Self {
        Self::new(lines, width, user::style(), user::ALIGNMENT, user::FLEX)
    }

    /// `width` is that of the container in which the bubble resides.
    pub fn new(
        text: impl Into<Text<'static>>,
        width: u16,
        style: Style,
        alignment: Alignment,
        flex: Flex,
    ) -> Self {
        let max_width = capped_content_width(width);
        let mut lines = wrap_text(&text.into(), max_width);
        let content_width = max_line_width(&lines);
        pad_rows_to_width(&mut lines, content_width);
        Self {
            lines,
            content_width,
            style,
            alignment,
            flex,
        }
    }
}

impl Bubble for ChatBubble {
    fn get_width(&self) -> u16 {
        bubble_width(self.content_width, BUBBLE_H_PAD)
    }

    fn get_height(&self) -> u16 {
        bubble_height(self.lines.len(), BUBBLE_V_PAD)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        render_bubble_box(
            area,
            buf,
            self.get_width(),
            self.flex,
            self.style,
            BUBBLE_H_PAD,
            BUBBLE_V_PAD,
            self.lines.clone(),
            self.alignment,
            false,
        );
    }
}

/// Snapshot renderer over in-progress assistant text.
///
/// Same left/start placement and blue/white style as an assistant
/// [`ChatBubble`]; while `active` every row renders italic to mark the
/// reply as still in progress, and no cursor glyph is drawn. Each
/// snapshot is sized on its own, so rows are padded and the box is
/// cleared to survive shrink/grow between ticks.
#[derive(Debug, Clone)]
pub struct StreamingBubble {
    lines: Vec<Line<'static>>,
    content_width: u16,
    style: Style,
}

mod streaming {
    use super::*;
    /// Italic marks the snapshot as still in progress; finished
    /// snapshots render upright like a plain assistant reply.
    pub(super) fn active_style(active: bool) -> Style {
        let base = super::assistant::style();
        if active {
            base.add_modifier(Modifier::ITALIC)
        } else {
            base
        }
    }
}

impl StreamingBubble {
    /// `width` is that of the container in which the bubble resides.
    /// `active` marks the snapshot as in progress: every row renders
    /// italic while streaming and upright once finished. No cursor glyph
    /// is rendered in either state.
    pub fn new(text: &Text<'static>, active: bool, width: u16) -> Self {
        let max_width = capped_content_width(width);
        let mut lines = wrap_text(text, max_width);
        let content_width = max_line_width(&lines);
        pad_rows_to_width(&mut lines, content_width);
        Self {
            lines,
            content_width,
            style: streaming::active_style(active),
        }
    }
}

impl Bubble for StreamingBubble {
    fn get_width(&self) -> u16 {
        bubble_width(self.content_width, BUBBLE_H_PAD)
    }

    fn get_height(&self) -> u16 {
        bubble_height(self.lines.len(), BUBBLE_V_PAD)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        render_bubble_box(
            area,
            buf,
            self.get_width(),
            Flex::Start,
            self.style,
            BUBBLE_H_PAD,
            BUBBLE_V_PAD,
            self.lines.clone(),
            Alignment::Left,
            true,
        );
    }
}

pub struct InfoBubble {
    title: Line<'static>,
}

mod info {
    use super::*;
    pub(super) const WIDTH_PERCENTAGE: u16 = 50;
    pub(super) const MAX_WIDTH: u16 = 60;
    pub(super) const MAX_TITLE_WIDTH: u16 = 40;
    pub(super) const HORIZONTAL_PADDING: u16 = 1;
    pub(super) const TRUNCATION_SUFFIX: &str = " ...";
    pub(super) fn style() -> Style {
        Style::new().fg(Color::LightYellow).italic()
    }
}

impl InfoBubble {
    pub fn new(line: Line<'static>, width: u16) -> Self {
        let max_width = eval_pct(width, info::WIDTH_PERCENTAGE).min(info::MAX_WIDTH);
        let title_width = line_width(&line)
            .min(info::MAX_TITLE_WIDTH - 2 * info::HORIZONTAL_PADDING)
            .min(max_width - 2 * info::HORIZONTAL_PADDING);
        let mut line = truncate_line(&line, title_width, Some(info::TRUNCATION_SUFFIX));
        pad_line_to_width(&mut line, title_width);
        Self { title: line }
    }
}

impl Bubble for InfoBubble {
    fn get_width(&self) -> u16 {
        bubble_width(line_width(&self.title), info::HORIZONTAL_PADDING)
    }

    fn get_height(&self) -> u16 {
        1
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        render_bubble_box(
            area,
            buf,
            self.get_width(),
            Flex::Start,
            info::style(),
            info::HORIZONTAL_PADDING,
            0,
            vec![self.title.clone()],
            Alignment::Left,
            false,
        );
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
    Line::from(Span::styled(label.to_string(), card_bubble::label_style()))
}

/// Single bold-white style for every front row (Latin-only demo).
fn apply_front_style(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| line.patch_style(card_bubble::front_style()))
        .collect()
}

/// The graded card's verdict row: the rating word in its own color, plus
/// — when a plan's interval is known — the wait until the next review in
/// the shared threshold color. `None` keeps the plain rating word so
/// static examples keep working.
fn build_rating_line(rating: Rating, next_interval_days: Option<f64>) -> Line<'static> {
    let mut spans = vec![
        Span::styled("Rating: ".to_string(), card_bubble::label_style()),
        Span::styled(
            rating.label().to_string(),
            Style::new().fg(rating.color()).bold(),
        ),
    ];
    if let Some(days) = next_interval_days {
        spans.push(Span::styled(
            format!(" · Next review in {}", format_review_interval(days)),
            Style::new().fg(next_review_color(days)),
        ));
    }
    Line::from(spans)
}

impl CardBubble {
    /// `width` is that of the container in which the bubble resides.
    pub fn new(state: &CardReviewState, width: u16) -> Self {
        let max_width = capped_content_width(width);
        let front_label = build_label_line(card_bubble::FRONT_LABEL);
        let front_rows = apply_front_style(wrap_text(&state.card.front, max_width));
        let back_label = build_label_line(card_bubble::BACK_LABEL);
        let back_rows: Vec<Line<'static>> = if state.shows_back() {
            wrap_text(&state.card.back, max_width)
        } else {
            Vec::new()
        };
        let rating_row: Option<Line<'static>> = state
            .rating()
            .map(|rating| build_rating_line(rating, state.next_interval_days));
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
        pad_rows_to_width(&mut lines, max_width);
        Self {
            lines,
            content_width: max_width,
            style: card_bubble::base_style(),
        }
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
    pub(super) const MIN_CONTENT_WIDTH: u16 = 10;
    pub(super) const BAR: &str = "┃ ";
    pub(super) const TRUNCATION_SUFFIX: &str = " ...";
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
    pub fn new(card: &crate::chat::card::Card, question: &Text<'static>, width: u16) -> Self {
        let max_width = capped_content_width(width);
        let quote_width = max_width.saturating_sub(2);
        let quote_lines = vec![
            build_quote_line(&card.front, quote_width),
            build_quote_line(&card.back, quote_width),
        ];
        let question_rows = wrap_text(question, max_width);
        let content_width = max_line_width(&quote_lines)
            .max(max_line_width(&question_rows))
            .max(reply::MIN_CONTENT_WIDTH)
            .min(max_width);
        let mut lines = quote_lines;
        lines.push(divider_line(content_width, reply::divider_style()));
        lines.extend(question_rows);
        pad_rows_to_width(&mut lines, content_width);
        Self {
            lines,
            content_width,
            style: user::style(),
        }
    }
}

impl Bubble for CardBubble {
    fn get_width(&self) -> u16 {
        bubble_width(self.content_width, BUBBLE_H_PAD)
    }

    fn get_height(&self) -> u16 {
        bubble_height(self.lines.len(), BUBBLE_V_PAD)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        render_bubble_box(
            area,
            buf,
            self.get_width(),
            Flex::Center,
            self.style,
            BUBBLE_H_PAD,
            BUBBLE_V_PAD,
            self.lines.clone(),
            Alignment::Left,
            true,
        );
    }
}

impl Bubble for ReplyBubble {
    fn get_width(&self) -> u16 {
        bubble_width(self.content_width, BUBBLE_H_PAD)
    }

    fn get_height(&self) -> u16 {
        bubble_height(self.lines.len(), BUBBLE_V_PAD)
    }

    fn render(&self, area: Rect, buf: &mut Buffer) {
        render_bubble_box(
            area,
            buf,
            self.get_width(),
            Flex::End,
            self.style,
            BUBBLE_H_PAD,
            BUBBLE_V_PAD,
            self.lines.clone(),
            Alignment::Right,
            true,
        );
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
            phase: crate::chat::card::CardReviewPhase::Prompting,
            next_interval_days: None,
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
            phase: crate::chat::card::CardReviewPhase::Revealed,
            ..state
        };
        let revealed_height = CardBubble::new(&revealed, 100).get_height();
        assert_eq!(prompting_height, 2 + BUBBLE_V_PAD * 2);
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
            phase: crate::chat::card::CardReviewPhase::Prompting,
            next_interval_days: None,
        };
        let long = CardReviewState {
            card: Card {
                id: "2".to_string(),
                front: Text::from(
                    "a much longer front that wraps across several rows of the card bubble",
                ),
                back: Text::from("an equally long back that also wraps across rows"),
            },
            phase: crate::chat::card::CardReviewPhase::Graded(Rating::Good),
            next_interval_days: None,
        };
        let short_bubble = CardBubble::new(&short, 100);
        let long_bubble = CardBubble::new(&long, 100);
        assert_eq!(short_bubble.get_width(), long_bubble.get_width());
        assert_eq!(short_bubble.content_width, long_bubble.content_width);
    }

    #[test]
    fn graded_rating_line_appends_color_coded_next_review() {
        fn next_review_span(line: &Line<'static>) -> (String, Option<Color>) {
            line.spans
                .iter()
                .find(|span| span.content.to_string().contains("Next review in"))
                .map(|span| (span.content.to_string(), span.style.fg))
                .expect("next-review span")
        }

        // One bucket per threshold: day+ plans read green, sub-hour plans
        // red, and the 6h window (boundary included) yellow.
        for (interval, shown, color) in [
            (3.0, " · Next review in 3d", Color::LightGreen),
            (0.01, " · Next review in 14m", Color::LightRed),
            (0.25, " · Next review in 6h", Color::LightYellow),
        ] {
            let line = build_rating_line(Rating::Good, Some(interval));
            assert_eq!(next_review_span(&line), (shown.to_string(), Some(color)));
        }
    }

    #[test]
    fn graded_without_interval_keeps_rating_line_plain() {
        let line = build_rating_line(Rating::Good, None);
        let text = line
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect::<String>();
        assert_eq!(text, "Rating: Good");
    }

    #[test]
    fn streaming_append_grows_and_finish_flips_active_without_cursor() {
        use crate::chat::message::{Message, MessageContent};

        let mut message = Message::new_streaming();
        assert!(message.append_streaming("hello"));
        assert!(message.append_streaming(" world"));
        let (text, active) = match &message.content {
            MessageContent::Streaming { text, active } => (text.clone(), *active),
            _ => panic!("expected streaming message"),
        };
        assert!(active);
        let active_bubble = StreamingBubble::new(&text, active, 100);
        let shown = active_bubble
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("hello world"), "append must grow content");
        assert!(
            !shown.contains("▌"),
            "no cursor glyph is rendered while active"
        );
        assert!(
            active_bubble.style.add_modifier.contains(Modifier::ITALIC),
            "active streaming bubble must render italic"
        );
        assert!(
            render_all_cells_italic(&active_bubble),
            "every row of an active bubble must render italic"
        );

        assert!(message.finish_streaming());
        let (text, active) = match &message.content {
            MessageContent::Streaming { text, active } => (text.clone(), *active),
            _ => panic!("expected streaming message"),
        };
        assert!(!active);
        let finished_bubble = StreamingBubble::new(&text, active, 100);
        let shown = finished_bubble
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(shown.contains("hello world"));
        assert!(
            !shown.contains("▌"),
            "no cursor glyph is rendered after finish"
        );
        assert!(
            !finished_bubble
                .style
                .add_modifier
                .contains(Modifier::ITALIC),
            "finished streaming bubble must not render italic"
        );
        assert!(
            !render_all_cells_italic(&finished_bubble),
            "no row of a finished bubble may render italic"
        );
    }

    /// The bubble box paints its style over the whole area and span
    /// styling never clears it, so every rendered row inherits the
    /// bubble style: all cells italic while active.
    fn render_all_cells_italic(bubble: &StreamingBubble) -> bool {
        let area = Rect::new(0, 0, bubble.get_width(), bubble.get_height());
        let mut buf = Buffer::empty(area);
        bubble.render(area, &mut buf);
        buf.content
            .iter()
            .all(|cell| cell.modifier.contains(Modifier::ITALIC))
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
