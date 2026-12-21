use ratatui::{
    buffer::Buffer,
    layout::{Alignment, Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Clear, Padding, Paragraph, Widget},
};

use crate::agent::{PostActionChoice, ProposalChoice, ProposalOutcome, ToolCall};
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

/// Light markdown for assistant-side text: `**bold**` becomes a bold span
/// without the asterisks, `*italic*` an italic span, and `` `code` `` a
/// cyan span. Unmatched markers stay literal. The scan runs over each
/// line's flattened (char, style) stream, so markers split across the
/// styled fragments assistant text arrives as (e.g. streaming chunks)
/// still match, and each fragment keeps its own base style. No
/// multi-line constructs: list/heading markers keep their literal text
/// while any inline markers inside them are still styled.
fn style_markdown(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines.into_iter().map(style_line_markdown).collect()
}

fn style_line_markdown(line: Line<'static>) -> Line<'static> {
    let chars: Vec<(char, Style)> = line
        .spans
        .iter()
        .flat_map(|span| span.content.chars().map(move |ch| (ch, span.style)))
        .collect();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let styled = markdown_marker_at(&chars, index).and_then(|(kind, marker_len)| {
            let inner_start = index + marker_len;
            (inner_start..chars.len())
                .find(|&at| matches_kind_at(&chars, at, kind))
                .filter(|&end| end > inner_start)
                .map(|end| (kind, marker_len, end))
        });
        match styled {
            Some((kind, marker_len, end)) => {
                for (ch, base) in &chars[index + marker_len..end] {
                    push_styled_char(&mut spans, *ch, markdown_style(kind, *base));
                }
                index = end + marker_len;
            }
            None => {
                let (ch, base) = chars[index];
                push_styled_char(&mut spans, ch, base);
                index += 1;
            }
        }
    }
    if spans.is_empty() {
        Line::default()
    } else {
        Line {
            spans,
            style: line.style,
            alignment: line.alignment,
        }
    }
}

/// The markdown marker starting at `index`, if any. `**` wins over a
/// lone `*` at the same position.
fn markdown_marker_at(chars: &[(char, Style)], index: usize) -> Option<(MarkdownKind, usize)> {
    match chars[index].0 {
        '*' if chars.get(index + 1).is_some_and(|(next, _)| *next == '*') => {
            Some((MarkdownKind::Bold, 2))
        }
        '*' => Some((MarkdownKind::Italic, 1)),
        '`' => Some((MarkdownKind::Code, 1)),
        _ => None,
    }
}

/// Whether the closing marker for `kind` starts at `index`.
fn matches_kind_at(chars: &[(char, Style)], index: usize, kind: MarkdownKind) -> bool {
    match kind {
        MarkdownKind::Bold => {
            chars[index].0 == '*' && chars.get(index + 1).is_some_and(|(next, _)| *next == '*')
        }
        MarkdownKind::Italic => chars[index].0 == '*',
        MarkdownKind::Code => chars[index].0 == '`',
    }
}

fn markdown_style(kind: MarkdownKind, base: Style) -> Style {
    match kind {
        MarkdownKind::Bold => base.add_modifier(Modifier::BOLD),
        MarkdownKind::Italic => base.add_modifier(Modifier::ITALIC),
        MarkdownKind::Code => base.fg(Color::LightCyan),
    }
}

/// Append one styled char, merging into the last span when its style
/// matches so styled runs stay single spans.
fn push_styled_char(spans: &mut Vec<Span<'static>>, ch: char, style: Style) {
    if let Some(last) = spans.last_mut() {
        if last.style == style {
            last.content.to_mut().push(ch);
            return;
        }
    }
    spans.push(Span::styled(ch.to_string(), style));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MarkdownKind {
    Bold,
    Italic,
    Code,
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
        Self::build(
            text,
            width,
            assistant::style(),
            assistant::ALIGNMENT,
            assistant::FLEX,
            true,
        )
    }

    pub fn new_user(lines: Vec<Line<'static>>, width: u16) -> Self {
        Self::build(
            lines,
            width,
            user::style(),
            user::ALIGNMENT,
            user::FLEX,
            false,
        )
    }

    /// `width` is that of the container in which the bubble resides.
    pub fn new(
        text: impl Into<Text<'static>>,
        width: u16,
        style: Style,
        alignment: Alignment,
        flex: Flex,
    ) -> Self {
        Self::build(text, width, style, alignment, flex, false)
    }

    fn build(
        text: impl Into<Text<'static>>,
        width: u16,
        style: Style,
        alignment: Alignment,
        flex: Flex,
        apply_markdown: bool,
    ) -> Self {
        let max_width = capped_content_width(width);
        let mut lines = wrap_text(&text.into(), max_width);
        if apply_markdown {
            lines = style_markdown(lines);
        }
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
        let mut lines = style_markdown(wrap_text(text, max_width));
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
/// Small quoted card context block on top (CARD chip + accent bar +
/// single-line truncated front/back excerpt, styled like the proposal
/// bubble's quotes), then the question text below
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
    pub(super) fn divider_style() -> Style {
        Style::new().fg(Color::DarkGray)
    }
}

/// The card text flattened to one line (`" / "` between rows) for
/// quoting; truncation and styling happen in [`build_bar_quote_line`].
fn joined_excerpt(text: &Text<'_>) -> String {
    text.lines
        .iter()
        .map(|line| line.to_string())
        .collect::<Vec<_>>()
        .join(" / ")
}

impl ReplyBubble {
    /// `width` is that of the container in which the bubble resides.
    ///
    /// Shrink-wraps: the box hugs the widest of the quoted excerpts and the
    /// wrapped question rows, capped at the 60% container share.
    pub fn new(card: &crate::chat::card::Card, question: &Text<'static>, width: u16) -> Self {
        let max_width = capped_content_width(width);
        let quote_width = max_width.saturating_sub(2);
        // Same quote styling as the proposal bubble: LightBlue chip and
        // bar, black normal-weight quoted text.
        let accent = Color::LightBlue;
        let quote_style = Style::new().fg(Color::Black);
        let mut quote_lines = vec![build_chip_line("CARD", accent)];
        quote_lines.push(build_bar_quote_line(
            &joined_excerpt(&card.front),
            quote_width,
            accent,
            quote_style,
        ));
        quote_lines.push(build_bar_quote_line(
            &joined_excerpt(&card.back),
            quote_width,
            accent,
            quote_style,
        ));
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

/// Right-aligned approval dialogue for one proposed [`ToolCall`].
///
/// Like [`ReplyBubble`] it shrink-wraps its content up to the 60% container
/// cap, but its flavour varies per action kind: a `NEW DECK` label with a
/// green bar for an add-deck call, `NEW CARD` with a blue bar for add-card.
/// The proposed arguments are quoted under the bar (truncated to one line
/// each), then a divider, then the dialogue row: while pending, the
/// `YES`/`NO`/`MODIFY` choices with the selection as a white chip; once
/// resolved, the outcome verdict.
#[derive(Debug, Clone)]
pub struct ProposalBubble {
    lines: Vec<Line<'static>>,
    content_width: u16,
    style: Style,
}

mod proposal {
    use super::*;
    pub(super) const MIN_CONTENT_WIDTH: u16 = 10;
    pub(super) fn label(call: &ToolCall) -> &'static str {
        match call {
            ToolCall::AddDeck(_) => "NEW DECK",
            ToolCall::AddCard(_) => "NEW CARD",
            ToolCall::SetCardTags(_) => "SET TAGS",
            ToolCall::UpdateDeckDescription(_) => "EDIT DECK",
        }
    }
    pub(super) fn accent(call: &ToolCall) -> Color {
        match call {
            ToolCall::AddDeck(_) => Color::LightGreen,
            ToolCall::UpdateDeckDescription(_) => Color::LightYellow,
            ToolCall::AddCard(_) | ToolCall::SetCardTags(_) => Color::LightBlue,
        }
    }
    pub(super) fn bar_style(accent: Color) -> Style {
        Style::new().fg(accent).bold()
    }
    pub(super) fn label_style(accent: Color) -> Style {
        Style::new().bg(accent).fg(Color::Black).bold()
    }
    pub(super) fn name_style() -> Style {
        Style::new().bold()
    }
    pub(super) fn dim_style() -> Style {
        Style::new().fg(Color::DarkGray).italic()
    }
    pub(super) fn selected_style() -> Style {
        Style::new().bg(Color::White).fg(Color::Black).bold()
    }
    pub(super) fn ok_style() -> Style {
        // Dark green: outcome lines render on the Gray user bubble.
        Style::new().fg(Color::Green).bold()
    }
    pub(super) fn err_style() -> Style {
        // Dark red: outcome lines render on the Gray user bubble.
        Style::new().fg(Color::Red).bold()
    }
}

/// Accent chip line shared by the proposal, continue-prompt, and reply
/// bubbles: one space of padding inside the span, black bold on accent.
fn build_chip_line(label: &str, accent: Color) -> Line<'static> {
    Line::from(Span::styled(
        format!(" {label} "),
        proposal::label_style(accent),
    ))
}

/// One quoted line under an accent bar, truncated to `width` — shared by
/// the proposal and reply bubbles so their quote styling cannot drift.
fn build_bar_quote_line(text: &str, width: u16, accent: Color, style: Style) -> Line<'static> {
    let bar = Span::styled(reply::BAR.to_string(), proposal::bar_style(accent));
    let excerpt = truncate_line(
        &Line::from(Span::styled(text.to_string(), style)),
        width,
        Some(reply::TRUNCATION_SUFFIX),
    );
    let mut spans = vec![bar];
    spans.extend(excerpt.spans);
    Line::from(spans)
}

/// The pending dialogue choices in fixed slots: every choice always
/// renders bracketed (`[ YES ]`, `[ NO ]`, `[ MODIFY ]`) joined by single
/// spaces, so span texts are byte-identical for any selection and only
/// the selected choice's style changes (white chip vs plain).
fn proposal_choice_spans(selection: ProposalChoice) -> Vec<Span<'static>> {
    let selected = match selection {
        ProposalChoice::Yes => 0,
        ProposalChoice::No => 1,
        ProposalChoice::Modify => 2,
    };
    choice_spans(&["YES", "NO", "MODIFY"], selected)
}

/// Fixed-slot dialogue choices: every label always renders bracketed
/// (`[ LABEL ]`) joined by single spaces, so span texts are
/// byte-identical for any selection and only the selected slot's style
/// changes (white chip vs plain).
fn choice_spans(labels: &[&str], selected: usize) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (index, label) in labels.iter().enumerate() {
        if index > 0 {
            spans.push(Span::raw(" "));
        }
        let text = format!("[ {label} ]");
        if index == selected {
            spans.push(Span::styled(text, proposal::selected_style()));
        } else {
            spans.push(Span::raw(text));
        }
    }
    spans
}

/// The dialogue/outcome row under the divider: the choices while pending
/// (the selection as a white-on-black chip, the others plain), or the
/// verdict line once resolved. Truncated to the bubble's content cap.
fn build_proposal_outcome_line(outcome: &ProposalOutcome, max_width: u16) -> Line<'static> {
    let line = match outcome {
        ProposalOutcome::Pending { selection } => Line::from(proposal_choice_spans(*selection)),
        ProposalOutcome::Approved { summary } => Line::from(vec![
            Span::styled("✓ Approved — ".to_string(), proposal::ok_style()),
            Span::raw(summary.clone()),
        ]),
        ProposalOutcome::Modified { summary } => Line::from(vec![
            Span::styled("✓ Modified & approved — ".to_string(), proposal::ok_style()),
            Span::raw(summary.clone()),
        ]),
        ProposalOutcome::Rejected => Line::from(Span::styled(
            "✗ Rejected".to_string(),
            proposal::err_style(),
        )),
        ProposalOutcome::Failed { summary } => Line::from(vec![
            Span::styled("✗ Failed — ".to_string(), proposal::err_style()),
            Span::raw(summary.clone()),
        ]),
    };
    truncate_line(&line, max_width, Some(reply::TRUNCATION_SUFFIX))
}

impl ProposalBubble {
    /// `width` is that of the container in which the bubble resides.
    pub fn new(call: &ToolCall, outcome: &ProposalOutcome, width: u16) -> Self {
        let max_width = capped_content_width(width);
        let accent = proposal::accent(call);
        let quote_width = max_width.saturating_sub(2);
        let mut lines = vec![build_chip_line(proposal::label(call), accent)];
        match call {
            ToolCall::AddDeck(args) => {
                lines.push(build_bar_quote_line(
                    &args.name,
                    quote_width,
                    accent,
                    proposal::name_style(),
                ));
                lines.push(build_bar_quote_line(
                    &args.description,
                    quote_width,
                    accent,
                    proposal::dim_style(),
                ));
            }
            ToolCall::AddCard(args) => {
                lines.push(build_bar_quote_line(
                    &args.deck_name,
                    quote_width,
                    accent,
                    proposal::name_style(),
                ));
                lines.push(build_bar_quote_line(
                    &format!("Front: {}", args.front),
                    quote_width,
                    accent,
                    Style::new(),
                ));
                lines.push(build_bar_quote_line(
                    &format!("Back: {}", args.back),
                    quote_width,
                    accent,
                    Style::new(),
                ));
                if !args.tags.is_empty() {
                    let tags = args
                        .tags
                        .iter()
                        .map(|tag| format!("{}={}", tag.key, tag.value))
                        .collect::<Vec<_>>()
                        .join(", ");
                    lines.push(build_bar_quote_line(
                        &format!("Tags: {tags}"),
                        quote_width,
                        accent,
                        proposal::dim_style(),
                    ));
                }
            }
            ToolCall::UpdateDeckDescription(args) => {
                lines.push(build_bar_quote_line(
                    &args.deck_name,
                    quote_width,
                    accent,
                    proposal::name_style(),
                ));
                lines.push(build_bar_quote_line(
                    &format!("Description: {}", args.description),
                    quote_width,
                    accent,
                    proposal::dim_style(),
                ));
            }
            ToolCall::SetCardTags(args) => {
                lines.push(build_bar_quote_line(
                    &args.deck_name,
                    quote_width,
                    accent,
                    proposal::name_style(),
                ));
                lines.push(build_bar_quote_line(
                    &format!("Front: {}", args.front),
                    quote_width,
                    accent,
                    Style::new(),
                ));
                let tags = args
                    .tags
                    .iter()
                    .map(|tag| format!("{}={}", tag.key, tag.value))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(build_bar_quote_line(
                    &format!("Tags: {tags}"),
                    quote_width,
                    accent,
                    proposal::dim_style(),
                ));
            }
        }
        let outcome_line = build_proposal_outcome_line(outcome, max_width);
        let content_width = max_line_width(&lines)
            .max(line_width(&outcome_line))
            .max(proposal::MIN_CONTENT_WIDTH)
            .min(max_width);
        lines.push(divider_line(content_width, reply::divider_style()));
        lines.push(outcome_line);
        pad_rows_to_width(&mut lines, content_width);
        Self {
            lines,
            content_width,
            style: user::style(),
        }
    }
}

impl Bubble for ProposalBubble {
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

/// Right-aligned post-action prompt shown after an approved tool call
/// runs: a `DONE` chip and the execution summary, a divider, then the
/// fixed-slot `CONTINUE REVIEW` / suggest choices while pending, or the
/// chosen verdict once resolved. Shrink-wraps like [`ProposalBubble`].
#[derive(Debug, Clone)]
pub struct ContinuePromptBubble {
    lines: Vec<Line<'static>>,
    content_width: u16,
    style: Style,
}

mod continue_prompt {
    use super::*;
    pub(super) const DONE_LABEL: &str = "DONE";
    pub(super) fn continue_label(choice: PostActionChoice, suggest_label: &str) -> String {
        match choice {
            PostActionChoice::ContinueReview => "CONTINUE REVIEW".to_string(),
            PostActionChoice::SuggestAnother => suggest_label.to_string(),
        }
    }
    pub(super) fn resolved_label(choice: PostActionChoice) -> &'static str {
        match choice {
            PostActionChoice::ContinueReview => "Continuing review",
            PostActionChoice::SuggestAnother => "Suggesting another card/action",
        }
    }
}

impl ContinuePromptBubble {
    /// `width` is that of the container in which the bubble resides.
    pub fn new(
        summary: &str,
        suggest_label: &str,
        selection: PostActionChoice,
        chosen: Option<PostActionChoice>,
        width: u16,
    ) -> Self {
        let max_width = capped_content_width(width);
        let chip = build_chip_line(continue_prompt::DONE_LABEL, Color::LightGreen);
        let summary_line = truncate_line(
            &Line::from(Span::styled(summary.to_string(), proposal::dim_style())),
            max_width,
            Some(reply::TRUNCATION_SUFFIX),
        );
        let outcome_line = match chosen {
            Some(choice) => Line::from(Span::styled(
                format!("✓ {}", continue_prompt::resolved_label(choice)),
                proposal::ok_style(),
            )),
            None => {
                let labels = [
                    continue_prompt::continue_label(
                        PostActionChoice::ContinueReview,
                        suggest_label,
                    ),
                    continue_prompt::continue_label(
                        PostActionChoice::SuggestAnother,
                        suggest_label,
                    ),
                ];
                let selected = match selection {
                    PostActionChoice::ContinueReview => 0,
                    PostActionChoice::SuggestAnother => 1,
                };
                Line::from(choice_spans(
                    &[labels[0].as_str(), labels[1].as_str()],
                    selected,
                ))
            }
        };
        let outcome_line = truncate_line(&outcome_line, max_width, Some(reply::TRUNCATION_SUFFIX));
        let content_width = max_line_width(&[chip.clone(), summary_line.clone()])
            .max(line_width(&outcome_line))
            .max(proposal::MIN_CONTENT_WIDTH)
            .min(max_width);
        let mut lines = vec![chip, summary_line];
        lines.push(divider_line(content_width, reply::divider_style()));
        lines.push(outcome_line);
        pad_rows_to_width(&mut lines, content_width);
        Self {
            lines,
            content_width,
            style: user::style(),
        }
    }
}

impl Bubble for ContinuePromptBubble {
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
                front: Text::from("naṉṟi"),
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
            (0.01, " · Next review in 14m", Color::Gray),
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
            back: Text::from("vaṇakkam"),
        };
        let bubble = ReplyBubble::new(&card, &Text::from("how do I pronounce this?"), 100);
        let text = bubble
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("hello"), "quote must reference card front");
        assert!(text.contains("vaṇakkam"), "quote must reference card back");
        assert!(text.contains("how do I pronounce this?"));
        // Quote styling matches the proposal bubble: LightBlue CARD chip,
        // LightBlue bar, black normal-weight quoted text.
        let chip = bubble
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("CARD"))
            .expect("CARD chip span");
        assert_eq!(chip.content.to_string(), " CARD ");
        assert_eq!(chip.style.bg, Some(Color::LightBlue));
        assert_eq!(chip.style.fg, Some(Color::Black));
        assert!(chip.style.add_modifier.contains(Modifier::BOLD));
        let bar = bubble
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("┃"))
            .expect("quote bar span");
        assert_eq!(bar.style.fg, Some(Color::LightBlue));
        assert!(bar.style.add_modifier.contains(Modifier::BOLD));
        let quoted = bubble
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("hello"))
            .expect("quoted front span");
        assert_eq!(quoted.style.fg, Some(Color::Black));
        assert!(
            !quoted.style.add_modifier.contains(Modifier::ITALIC),
            "quoted text is normal weight, not italic"
        );
    }

    #[test]
    fn proposal_bubble_flavors_pending_and_outcome() {
        use crate::agent::{AddCardArgs, AddDeckArgs, UpdateDeckDescriptionArgs};

        fn bubble_text(bubble: &ProposalBubble) -> String {
            bubble
                .lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        }
        fn span_fg(bubble: &ProposalBubble, needle: &str) -> Option<Color> {
            bubble
                .lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.contains(needle))
                .and_then(|span| span.style.fg)
        }

        let deck_call = ToolCall::AddDeck(AddDeckArgs {
            name: "Fruits".to_string(),
            description: "Fruit vocabulary".to_string(),
        });
        let pending = ProposalOutcome::Pending {
            selection: ProposalChoice::Yes,
        };
        let deck = ProposalBubble::new(&deck_call, &pending, 100);
        let deck_text = bubble_text(&deck);
        assert!(deck_text.contains("NEW DECK"), "deck label must show");
        assert!(deck_text.contains("Fruits"), "deck name must be quoted");
        assert!(
            deck_text.contains("Fruit vocabulary"),
            "deck description must be quoted"
        );
        let deck_label = deck
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("NEW DECK"))
            .expect("deck label chip span");
        assert_eq!(deck_label.content.to_string(), " NEW DECK ");
        assert_eq!(deck_label.style.bg, Some(Color::LightGreen));
        assert_eq!(deck_label.style.fg, Some(Color::Black));
        assert!(deck_label.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(span_fg(&deck, "NEW DECK"), Some(Color::Black));
        // The default selection is YES, rendered as the white chip.
        assert!(deck_text.contains("[ YES ]"), "YES chip must render");
        let yes_span = deck
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("[ YES ]"))
            .expect("YES chip span");
        assert_eq!(yes_span.style.bg, Some(Color::White));
        assert_eq!(yes_span.style.fg, Some(Color::Black));

        let card_call = ToolCall::AddCard(AddCardArgs {
            deck_name: "Fruits".to_string(),
            front: "apple".to_string(),
            back: "a round fruit".to_string(),
            tags: Vec::new(),
        });
        let card = ProposalBubble::new(&card_call, &pending, 100);
        let card_text = bubble_text(&card);
        assert!(card_text.contains("NEW CARD"), "card label must show");
        assert!(card_text.contains("Front: apple"), "front must be quoted");
        assert!(
            card_text.contains("Back: a round fruit"),
            "back must be quoted"
        );
        let card_label = card
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("NEW CARD"))
            .expect("card label chip span");
        assert_eq!(card_label.content.to_string(), " NEW CARD ");

        let update_call = ToolCall::UpdateDeckDescription(UpdateDeckDescriptionArgs {
            deck_name: "Fruits".to_string(),
            description: "All about fruit".to_string(),
        });
        let update_bubble = ProposalBubble::new(&update_call, &pending, 100);
        let update_text = bubble_text(&update_bubble);
        assert!(update_text.contains("EDIT DECK"), "edit label must show");
        assert!(
            update_text.contains("Description: All about fruit"),
            "description must be quoted"
        );
        assert_eq!(card_label.style.bg, Some(Color::LightBlue));
        assert_eq!(card_label.style.fg, Some(Color::Black));
        assert!(card_label.style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(span_fg(&card, "NEW CARD"), Some(Color::Black));

        let approved = ProposalBubble::new(
            &deck_call,
            &ProposalOutcome::Approved {
                summary: "Deck 'Fruits' created".to_string(),
            },
            100,
        );
        assert!(
            bubble_text(&approved).contains("✓ Approved — Deck 'Fruits' created"),
            "approved outcome must render its summary"
        );
        // Outcome text sits on the Gray bubble: dark bold fg, not Light*.
        let outcome_fg = |bubble: &ProposalBubble, needle: &str| {
            bubble
                .lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .find(|span| span.content.contains(needle))
                .map(|span| (span.style.fg, span.style.add_modifier))
        };
        let (fg, mods) = outcome_fg(&approved, "✓ Approved").expect("approved span");
        assert_eq!(fg, Some(Color::Green));
        assert!(mods.contains(Modifier::BOLD));

        let failed = ProposalBubble::new(
            &deck_call,
            &ProposalOutcome::Failed {
                summary: "boom".to_string(),
            },
            100,
        );
        let (fg, mods) = outcome_fg(&failed, "✗ Failed").expect("failed span");
        assert_eq!(fg, Some(Color::Red));
        assert!(mods.contains(Modifier::BOLD));
    }

    #[test]
    fn proposal_choice_spans_keep_texts_stable_for_every_selection() {
        let texts = |spans: &[Span<'static>]| {
            spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<Vec<_>>()
        };
        let expected = vec![
            "[ YES ]".to_string(),
            " ".to_string(),
            "[ NO ]".to_string(),
            " ".to_string(),
            "[ MODIFY ]".to_string(),
        ];
        for selection in [
            ProposalChoice::Yes,
            ProposalChoice::No,
            ProposalChoice::Modify,
        ] {
            let spans = proposal_choice_spans(selection);
            assert_eq!(texts(&spans), expected, "span texts must not shift");
            let selected = spans
                .iter()
                .filter(|span| {
                    span.style.bg == Some(Color::White)
                        && span.style.fg == Some(Color::Black)
                        && span.style.add_modifier.contains(Modifier::BOLD)
                })
                .collect::<Vec<_>>();
            assert_eq!(selected.len(), 1, "exactly one inverted chip");
            let others_plain = spans
                .iter()
                .filter(|span| !std::ptr::eq(*span, selected[0]))
                .all(|span| span.style.bg.is_none() && span.style.fg.is_none());
            assert!(others_plain, "unselected choices stay plain");
        }
    }

    #[test]
    fn continue_prompt_slots_stable_and_resolved_texts_render() {
        fn bubble_text(bubble: &ContinuePromptBubble) -> String {
            bubble
                .lines
                .iter()
                .map(|line| line.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        }
        let texts = |spans: &[Span<'static>]| {
            spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<Vec<_>>()
        };
        // Slot texts are identical regardless of selection (style-only).
        assert_eq!(
            texts(&choice_spans(
                &["CONTINUE REVIEW", "SUGGEST ANOTHER CARD"],
                0
            )),
            texts(&choice_spans(
                &["CONTINUE REVIEW", "SUGGEST ANOTHER CARD"],
                1
            ))
        );

        for selection in [
            PostActionChoice::ContinueReview,
            PostActionChoice::SuggestAnother,
        ] {
            let bubble = ContinuePromptBubble::new(
                "Card 'appā' added to tamil-vocab",
                "SUGGEST ANOTHER CARD",
                selection,
                None,
                100,
            );
            let text = bubble_text(&bubble);
            assert!(text.contains(" DONE "), "DONE chip must render: {text}");
            assert!(
                text.contains("Card 'appā' added to tamil-vocab"),
                "summary must render: {text}"
            );
            assert!(text.contains("[ CONTINUE REVIEW ]"), "{text}");
            assert!(text.contains("[ SUGGEST ANOTHER CARD ]"), "{text}");
        }
        let chip = ContinuePromptBubble::new(
            "summary",
            "SUGGEST ANOTHER CARD",
            PostActionChoice::ContinueReview,
            None,
            100,
        )
        .lines[0]
            .spans[0]
            .clone();
        assert_eq!(chip.content.to_string(), " DONE ");
        assert_eq!(chip.style.bg, Some(Color::LightGreen));
        assert_eq!(chip.style.fg, Some(Color::Black));

        let continued = ContinuePromptBubble::new(
            "summary",
            "SUGGEST ANOTHER CARD",
            PostActionChoice::ContinueReview,
            Some(PostActionChoice::ContinueReview),
            100,
        );
        assert!(bubble_text(&continued).contains("✓ Continuing review"));
        // Resolved line sits on the Gray bubble: dark bold fg.
        let continued_span = continued
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("Continuing review"))
            .expect("continued span");
        assert_eq!(continued_span.style.fg, Some(Color::Green));
        assert!(continued_span.style.add_modifier.contains(Modifier::BOLD));
        let suggested = ContinuePromptBubble::new(
            "summary",
            "SUGGEST ANOTHER ACTION",
            PostActionChoice::SuggestAnother,
            Some(PostActionChoice::SuggestAnother),
            100,
        );
        assert!(bubble_text(&suggested).contains("✓ Suggesting another card/action"));
        let suggested_span = suggested
            .lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .find(|span| span.content.contains("Suggesting another"))
            .expect("suggested span");
        assert_eq!(suggested_span.style.fg, Some(Color::Green));
        assert!(suggested_span.style.add_modifier.contains(Modifier::BOLD));
    }

    #[test]
    fn assistant_bubble_styles_markdown_and_keeps_user_text_literal() {
        fn bold_span_text(bubble: &ChatBubble) -> Option<String> {
            bubble
                .lines
                .iter()
                .flat_map(|line| line.spans.iter())
                .find(|span| span.style.add_modifier.contains(Modifier::BOLD))
                .map(|span| span.content.to_string())
        }

        let assistant = ChatBubble::new_assistant(Text::from("- **Spanish**: padre"), 100);
        let text = assistant
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !text.contains("**"),
            "bold markers must be stripped: {text}"
        );
        assert!(
            text.contains("- Spanish: padre"),
            "list prefix stays literal"
        );
        assert_eq!(bold_span_text(&assistant).as_deref(), Some("Spanish"));

        let unmatched = ChatBubble::new_assistant(Text::from("**open"), 100);
        let text = unmatched
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("**open"), "unmatched marker stays literal");

        let styled = style_markdown(vec![Line::from("*word* and `code`")]);
        let italic = styled[0]
            .spans
            .iter()
            .find(|span| span.style.add_modifier.contains(Modifier::ITALIC))
            .expect("italic span");
        assert_eq!(italic.content.to_string(), "word");
        let code = styled[0]
            .spans
            .iter()
            .find(|span| span.style.fg == Some(Color::LightCyan))
            .expect("code span");
        assert_eq!(code.content.to_string(), "code");

        // Streaming chunks arrive as separate spans, splitting markers
        // across fragments: the scan must still match them.
        let fragmented = style_markdown(vec![Line::from(vec![
            Span::raw("**"),
            Span::raw("Spanish"),
            Span::raw("**"),
        ])]);
        let bold = fragmented[0]
            .spans
            .iter()
            .find(|span| span.style.add_modifier.contains(Modifier::BOLD))
            .expect("bold span across fragments");
        assert_eq!(bold.content.to_string(), "Spanish");
        assert!(
            !fragmented[0].to_string().contains('*'),
            "fragmented markers must be stripped"
        );

        let user = ChatBubble::new_user(vec![Line::from("**literal**")], 100);
        let text = user
            .lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("**literal**"),
            "user text must stay untouched: {text}"
        );
        assert_eq!(bold_span_text(&user), None);
    }
}
