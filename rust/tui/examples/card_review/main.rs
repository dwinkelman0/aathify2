//! Tamil vocab card review over a temp Postgres database.
//!
//! Startup creates a throwaway database (dropped again on exit), applies the
//! Flyway migrations straight from `flyway/migrations/`, and seeds the demo
//! deck; the next card, deck list, and review writes then all go through
//! SQL. Review shows the card front with a key guide bar; Waiting shows the
//! graded card (or, for a completed deck, just the bars) with a `SPACE next`
//! hint — the grade carries the planned next-review interval, shown on the
//! card's rating line and color-coded by the shared thresholds in `card.rs`.
//! Both modes also carry a deck status line (due/Reviewed counts from SQL
//! as red/yellow/green chips, plus a "Next card due in …" chip when nothing
//! is due) above the guide bar. CardHelp and Ask swap the guide bar for a
//! text input. `/` in CardHelp/Ask pops a deck picker; a picked deck with
//! nothing due lands in Waiting.
//!
//! The admin connection comes from `AATHIFY_ADMIN_DATABASE_URL`, else from
//! `DATABASE_URL` with its database path swapped for `postgres`, else a
//! localhost default. Connection URLs are never printed.

use std::{
    collections::VecDeque,
    future::Future,
    io::{self, Stdout},
    path::PathBuf,
    pin::Pin,
    sync::mpsc::{self, Receiver, Sender},
    time::{Duration, Instant},
};

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Utc};
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span, Text},
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph},
    Frame, Terminal,
};
use serde_json::{json, Map, Value as JsonValue};
use srs_db::{DayForecast, DbSession, Deck, DeckCard, DeckReviewStatus, DueCard, ReviewInput};
use srs_tui::agent::{
    AddCardArgs, AddDeckArgs, DriverEvent, PendingToolCall, PostActionChoice, ProposalChoice,
    ProposalOutcome, ProviderConfig, RigDriver, RigMessage, SetCardTagsArgs, TagValue, ToolCall,
    UpdateDeckDescriptionArgs,
};
use srs_tui::chat::{
    card::{
        format_review_interval, next_review_color, Card, CardReviewPhase, CardReviewState, Rating,
        ReviewTiming, LATER_COLOR, SOON_COLOR, TODAY_COLOR,
    },
    chat_history::ChatHistory,
    chat_input::ChatInput,
    message::{Message, MessageId},
};
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tokio_postgres::NoTls;
use uuid::Uuid;

const GREETING: &str =
    "Hello! I can quiz you, answer questions about your cards, or draft new ones.";

const GUIDE_REVIEW: &str = "1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_WAITING: &str = "SPACE next · 1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_APPROVING: &str = "←/→ choose · Enter select · Y YES · N NO · M MODIFY";
const GUIDE_POST_APPROVAL: &str = "←/→ choose · Enter select · C continue · S suggest another";
const GUIDE_EDITING: &str = "Tab/↑↓ field · ←→/↑↓ deck · Enter submit · Esc back";
const GUIDE_DECK_FORM: &str = "Tab/↑↓ field · Enter submit · Esc back";

/// System-prompt segments, kept as plain text files so the wording can
/// be read and tweaked without digging through code. `include_str!`
/// paths are relative to this file (`examples/card_review/`).
const SYSTEM_BASE: &str = include_str!("../../prompts/system_base.txt");
const ACTIVE_DECK_SEGMENT: &str = include_str!("../../prompts/active_deck.txt");
const CARD_CONTEXT_SEGMENT: &str = include_str!("../../prompts/card_context.txt");
const SUGGEST_NEXT_SEGMENT: &str = include_str!("../../prompts/suggest_next.txt");
const LATIN_ONLY_SEGMENT: &str = include_str!("../../prompts/latin_only.txt");

/// Build the per-turn system prompt from the text-file segments: the
/// base (direct, no-flattery style), the active-deck pinning (deck
/// list and cards themselves travel in the queued session context, not
/// repeated here), an optional CardHelp card, the Suggest directive,
/// and the Latin-only output rule.
fn build_system_prompt(
    active_deck: Option<&Deck>,
    card: Option<&Card>,
    recommend_next: bool,
) -> String {
    let mut prompt = SYSTEM_BASE.trim().to_string();
    if let Some(deck) = active_deck {
        prompt.push(' ');
        prompt.push_str(
            &ACTIVE_DECK_SEGMENT
                .trim()
                .replace("{deck_name}", &deck.name)
                .replace("{deck_description}", &deck.description),
        );
    }
    if let Some(card) = card {
        prompt.push(' ');
        prompt.push_str(
            &CARD_CONTEXT_SEGMENT
                .trim()
                .replace("{front}", &card.front.to_string())
                .replace("{back}", &card.back.to_string()),
        );
    }
    if recommend_next {
        prompt.push(' ');
        prompt.push_str(SUGGEST_NEXT_SEGMENT.trim());
    }
    prompt.push(' ');
    prompt.push_str(LATIN_ONLY_SEGMENT.trim());
    prompt
}

/// The cards-in-a-deck section shared by the session snapshot and the
/// deck-switch note: one `front "…" / back "…"` line per card.
fn cards_section(cards: &[DeckCard]) -> String {
    if cards.is_empty() {
        return "- (no cards yet)".to_string();
    }
    cards
        .iter()
        .map(|card| format!("- front \"{}\" / back \"{}\"", card.front, card.back))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The full session-start context snapshot queued once before the first
/// turn: every deck with its description, the active deck, and all
/// cards in the active deck. Plain text only — no ids or timestamps.
fn build_session_context(decks: &[Deck], active: &Deck, cards: &[DeckCard]) -> String {
    let mut context = String::from("Session context:\nDecks:\n");
    for deck in decks {
        context.push_str(&format!("- {}: {}\n", deck.name, deck.description));
    }
    context.push_str(&format!("Active deck: {}\n", active.name));
    context.push_str("Cards in the active deck:\n");
    context.push_str(&cards_section(cards));
    context
}

const HELP_TEXT: &str = "Help: 1-4 grade the card · Space shows the next card · \
    / picks a deck · Esc asks a question · Ctrl-C quits. Type below and press Enter.";

const ASK_TEXT: &str = "Ask about your Tamil cards below. Press '/' to pick a deck.";

const DECK_NAME: &str = "tamil-vocab";
const DECK_DESCRIPTION: &str = "Everyday spoken Tamil (kotuntamil) tuned to the Madurai \
    dialect: greetings, family, and daily conversation. Learning goal: \
    handle ordinary conversations in Madurai Tamil. Cards are English \
    front, ISO 15919 transliteration back.";

/// Seed pairs (ISO 15919 transliteration, english gloss) for the demo
/// deck. Fronts are single-line ASCII English glosses to recall, backs
/// are ISO 15919 romanizations; Tamil script is dropped to avoid
/// terminal shaping issues.
/// One seed card's (key, value) tag assignments.
type SeedTags = &'static [(&'static str, &'static str)];

const TAMIL_VOCAB: [(&str, &str, SeedTags); 12] = [
    (
        "vaṇakkam",
        "hello",
        &[("part_of_speech", "phrase"), ("usage", "informal")],
    ),
    (
        "naṉṟi",
        "thank you",
        &[("part_of_speech", "phrase"), ("usage", "informal")],
    ),
    (
        "taṇṇīr",
        "water",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "vīṭu",
        "house",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "puttakam",
        "book",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "naṇpaṉ",
        "friend",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "cāppāṭu",
        "food / meal",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "paḷḷi",
        "school",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "maram",
        "tree",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "pūṉai",
        "cat",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "nāy",
        "dog",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
    (
        "cantōṣam",
        "happiness",
        &[("part_of_speech", "noun"), ("usage", "neutral")],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Review,
    Waiting,
    CardHelp,
    Ask,
    /// A tool proposal bubble has grabbed focus: arrows and Y/N/M choose,
    /// everything else is ignored until the proposal resolves.
    Approving,
    /// Editing the pending proposal's arguments in the input box (the
    /// proposal bubble above is the quote being edited).
    EditingProposal,
    /// An approved action ran; the post-action prompt (continue review
    /// vs suggest another) owns focus until the user picks one.
    PostApproval,
    /// The human deck create/edit form (from the `/` picker) owns focus.
    DeckForm,
}

/// The UI's answer to one paused tool-call batch, sent back to the
/// producer thread blocked on it: `Continue` records the results into
/// the run history and abandons the run without another model call;
/// `Provide` records them and resumes the run (streamed follow-up, then
/// possibly the next batch). Each pair is `(call id, result text)`.
enum BatchDecision {
    Continue(Vec<(String, String)>),
    Provide(Vec<(String, String)>),
}

impl BatchDecision {
    /// The `(call id, result)` pairs recorded so far in an awaiting
    /// proposal, drained for sending back to the producer.
    fn from_results(results: &mut Vec<(PendingToolCall, String)>, provide: bool) -> BatchDecision {
        let pairs = results
            .drain(..)
            .map(|(call, result)| (call.id, result))
            .collect();
        if provide {
            BatchDecision::Provide(pairs)
        } else {
            BatchDecision::Continue(pairs)
        }
    }
}

/// One delta (or the end) of an agent turn, arriving from the producer
/// thread that runs it. At a tool-call batch the producer pauses until
/// the UI answers on the batch's `reply` oneshot.
enum AgentEvent {
    Text(String),
    ToolCalls {
        calls: Vec<PendingToolCall>,
        reply: oneshot::Sender<BatchDecision>,
    },
    Done {
        history: Vec<RigMessage>,
    },
    Abandoned {
        history: Vec<RigMessage>,
    },
    Error(String),
}

/// A queued Ask/CardHelp submit: the typed text plus, for CardHelp, the
/// current card's front/back as plain context for rebuilding the system
/// prompt when the turn eventually starts. No system prompt is stored —
/// it is rebuilt fresh (with the then-current deck list) at turn start.
struct PendingSubmit {
    user_text: String,
    card_context: Option<(String, String)>,
}

/// A turn currently streaming into its bubble. `card_context` is the
/// CardHelp card (front/back) the turn was built with, carried so a
/// follow-up round inside the same run can rebuild the same card
/// context; `user_text` is the turn's prompt, restored into the agent
/// history on error so it resends next turn (the Rig prompt itself
/// carries it into `full_history` on success).
struct AgentStream {
    id: MessageId,
    rx: Receiver<AgentEvent>,
    card_context: Option<(String, String)>,
    user_text: String,
}

/// A proposal awaiting the user's decision, with everything needed to
/// answer the producer's paused tool-call batch at resolution: the
/// batch's `reply` oneshot is held (unsent) while proposals drain, and
/// sent exactly once — `Continue` when every call was rejected/failed
/// or the user picks Continue at the post-action prompt, `Provide` when
/// the user picks Suggest (the run resumes in-thread).
struct AwaitingProposal {
    /// Message id of the proposal bubble currently on screen.
    proposal_id: MessageId,
    /// The call currently being proposed.
    current: PendingToolCall,
    /// Remaining calls from the same batch, proposed one at a time.
    queue: VecDeque<PendingToolCall>,
    /// (call, result) pairs resolved so far in this batch.
    results: Vec<(PendingToolCall, String)>,
    /// Last approved/modified (summary, call), for the DONE prompt once
    /// the queue drains; `None` while nothing was approved.
    approved: Option<(String, ToolCall)>,
    /// The paused producer's decision channel for this batch.
    reply: Option<oneshot::Sender<BatchDecision>>,
}

struct App {
    history: ChatHistory,
    input: ChatInput,
    mode: Mode,
    db: DbSession,
    handle: Handle,
    /// Temp-database URL the session runs on, kept so a dropped connection
    /// can try exactly one reconnect mid-session. Carries credentials —
    /// never print or log it.
    temp_db_url: String,
    /// Latched when that reconnect attempt fails: the server is unreachable,
    /// one notice was posted, and every further DB call is a no-op until the
    /// example is restarted. Scroll, input, help, and quit stay live.
    db_down: bool,
    deck_id: Uuid,
    /// Deck currently being studied: shown in the Ask/CardHelp input
    /// title and deck picker, and injected into the agent system prompt.
    active_deck: Option<Deck>,
    /// Card under review, or the one just graded while Waiting (question
    /// context and the grade write); cleared when a push finds none due, so
    /// a completed deck's Waiting state has no current card.
    current: Option<DueCard>,
    /// Instant the current card was shown; a grade reports the elapsed
    /// thinking time as the review duration.
    card_shown_at: Instant,
    /// Review id for the card under review, regenerated per card shown and
    /// stable across failed writes so a retry replays the same id and
    /// `apply_review_push` stays idempotent on it.
    pending_review_id: Uuid,
    decks: Vec<Deck>,
    /// The `/` study checklist while open.
    dialog: Option<StudyDialog>,
    /// Active study filter for the due queue and status counts.
    study_filter: StudyFilter,
    /// Deck review-status counts for the status line, refreshed after every
    /// card push, grade, and deck change. `None` until the first successful
    /// refresh; a database that goes down keeps the last counts on screen.
    status: Option<DeckReviewStatus>,
    /// Latest workload forecast for the status bar outlook segment;
    /// `None` until the first successful refresh.
    forecast: Option<Vec<DayForecast>>,
    /// Code-level review timing config (no settings UI), passed to SQL
    /// on every `plan_review`/`deck_review_status` call.
    timing: ReviewTiming,
    /// The agent turn currently streaming into its bubble, if any.
    agent_stream: Option<AgentStream>,
    /// Ask/CardHelp submits typed while a turn streams or a proposal
    /// awaits; their user bubbles (and conversation queueing) happen
    /// only when their turn actually starts.
    pending_submits: VecDeque<PendingSubmit>,
    /// The tool proposal currently awaiting YES/NO/MODIFY, if any.
    awaiting: Option<AwaitingProposal>,
    /// Multi-turn agent state as Rig messages: the session/deck/studied
    /// system notes this UI pushes, plus each completed run's
    /// `full_history` adopted wholesale on Done/Abandoned. (Named
    /// `agent_history` because `history` is the chat-bubble history.)
    agent_history: Vec<RigMessage>,
    /// MODIFY form fields while `EditingProposal` is active; empty in
    /// every mode.
    edit_fields: Vec<ModifyField>,
    /// Human deck create/edit form while `DeckForm` is active.
    deck_form: Option<DeckFormState>,
    /// Which edit field has keyboard focus.
    edit_focus: usize,
}

/// Format tag assignments for the MODIFY Tags field:
/// comma-separated `key=value` pairs (empty when untagged).
fn format_tag_values(tags: &[TagValue]) -> String {
    tags.iter()
        .map(|tag| format!("{}={}", tag.key, tag.value))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Parse the MODIFY Tags field: comma-separated `key=value` pairs,
/// whitespace-tolerant; empty text is no tags. Any nonempty part
/// without `=` or with an empty key/value is an error.
fn parse_tag_values(text: &str) -> Result<Vec<TagValue>, String> {
    let mut tags = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let Some((key, value)) = part.split_once('=') else {
            return Err(format!("tag '{part}' is not in key=value form"));
        };
        let (key, value) = (key.trim(), value.trim());
        if key.is_empty() || value.is_empty() {
            return Err(format!("tag '{part}' has an empty key or value"));
        }
        tags.push(TagValue {
            key: key.to_string(),
            value: value.to_string(),
        });
    }
    Ok(tags)
}

/// The MODIFY form's fields for a proposed call: (label, current value)
/// per editable argument, in display order.
fn form_fields_for_call(call: &ToolCall) -> Vec<(String, String)> {
    match call {
        ToolCall::AddDeck(args) => vec![
            ("Name".to_string(), args.name.clone()),
            ("Description".to_string(), args.description.clone()),
        ],
        ToolCall::AddCard(args) => vec![
            ("Deck".to_string(), args.deck_name.clone()),
            ("Front".to_string(), args.front.clone()),
            ("Back".to_string(), args.back.clone()),
            ("Tags".to_string(), format_tag_values(&args.tags)),
        ],
        ToolCall::SetCardTags(args) => vec![
            ("Deck".to_string(), args.deck_name.clone()),
            ("Front".to_string(), args.front.clone()),
            ("Tags".to_string(), format_tag_values(&args.tags)),
        ],
        ToolCall::UpdateDeckDescription(args) => vec![
            ("Deck".to_string(), args.deck_name.clone()),
            ("Description".to_string(), args.description.clone()),
        ],
    }
}

/// Validate a human-created deck name: non-empty after trimming and not
/// an exact duplicate of an existing deck name.
fn validate_new_deck_name(name: &str, existing: &[Deck]) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Deck name is required.".to_string());
    }
    if existing.iter().any(|deck| deck.name == name) {
        return Err(format!("Deck named '{name}' already exists."));
    }
    Ok(())
}

/// One MODIFY form field: either free text or a select over a fixed
/// option list (the AddCard deck, which must name an existing deck).
#[derive(Debug, Clone)]
enum ModifyFieldKind {
    Text(ChatInput),
    Select { options: Vec<String>, index: usize },
}

#[derive(Debug, Clone)]
struct ModifyField {
    label: String,
    kind: ModifyFieldKind,
}

/// Whether the human deck form creates a deck or edits one's description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeckFormKind {
    Create,
    Edit { deck_id: Uuid },
}

/// The human deck create/edit form: text fields reused from the MODIFY
/// machinery (Create: Name + Description; Edit: Description only).
struct DeckFormState {
    kind: DeckFormKind,
    fields: Vec<ModifyField>,
    focus: usize,
}

/// The active study filter: deck ids (empty = all decks) plus a tag
/// filter object mapping tag keys to accepted values (OR within a key,
/// AND across keys; `{}` = no tag restriction).
#[derive(Clone, Debug, PartialEq)]
struct StudyFilter {
    deck_ids: Vec<Uuid>,
    tag_filter: JsonValue,
}

impl Default for StudyFilter {
    fn default() -> Self {
        Self {
            deck_ids: Vec::new(),
            tag_filter: json!({}),
        }
    }
}

/// One tag-key column of the study checklist dialog.
struct TagAxisState {
    key: String,
    values: Vec<String>,
    selected: Vec<bool>,
}

/// The `/` study-mode checklist: a Decks column plus one column per tag
/// axis with at least one value. `column`/`cursor` are the focus.
struct StudyDialog {
    decks: Vec<Deck>,
    deck_selected: Vec<bool>,
    axes: Vec<TagAxisState>,
    column: usize,
    cursor: usize,
}

/// Row count of one checklist column (Decks includes the trailing
/// "New deck…" row, so it is deck count + 1).
fn dialog_rows(dialog: &StudyDialog, column: usize) -> usize {
    if column == 0 {
        dialog.decks.len() + 1
    } else {
        dialog.axes[column - 1].values.len()
    }
}

/// Build the SQL tag-filter object from checklist axes: groups with no
/// selected values are omitted; nothing selected yields `{}`.
fn build_tag_filter(axes: &[TagAxisState]) -> JsonValue {
    let mut filter = Map::new();
    for axis in axes {
        let values: Vec<JsonValue> = axis
            .values
            .iter()
            .zip(&axis.selected)
            .filter(|(_, selected)| **selected)
            .map(|(value, _)| json!(value.clone()))
            .collect();
        if !values.is_empty() {
            filter.insert(axis.key.clone(), JsonValue::Array(values));
        }
    }
    JsonValue::Object(filter)
}

/// Deck ids checked in the checklist, in deck order.
fn selected_deck_ids(decks: &[Deck], selected: &[bool]) -> Vec<Uuid> {
    decks
        .iter()
        .zip(selected)
        .filter(|(_, is_selected)| **is_selected)
        .map(|(deck, _)| deck.id)
        .collect()
}

/// Human summary of selected tag values for the session-context note,
/// or `"none"` when nothing is selected.
fn tag_filter_summary(axes: &[TagAxisState]) -> String {
    let pairs: Vec<String> = axes
        .iter()
        .flat_map(|axis| {
            axis.values
                .iter()
                .zip(&axis.selected)
                .filter(|(_, selected)| **selected)
                .map(move |(value, _)| format!("{}={value}", axis.key))
        })
        .collect();
    if pairs.is_empty() {
        "none".to_string()
    } else {
        pairs.join(", ")
    }
}

impl ModifyField {
    fn text_field(label: &str, value: &str) -> Self {
        let mut input = ChatInput::default();
        input.set_text(value);
        Self {
            label: label.to_string(),
            kind: ModifyFieldKind::Text(input),
        }
    }

    /// The field's current value: the typed text, or the selected option.
    fn value(&self) -> String {
        match &self.kind {
            ModifyFieldKind::Text(input) => input.text(),
            ModifyFieldKind::Select { options, index } => {
                options.get(*index).cloned().unwrap_or_default()
            }
        }
    }
}

/// Current value of a form field (see [`ModifyField::value`]).
fn modify_field_value(field: &ModifyField) -> String {
    field.value()
}

/// Current deck of the AddCard form's deck select — the same value
/// extraction as [`modify_field_value`], named for the deck field.
fn deck_field_value(field: &ModifyField) -> String {
    field.value()
}

/// Every form field's current value, in display order, for submit.
fn field_values(fields: &[ModifyField]) -> Vec<String> {
    fields.iter().map(modify_field_value).collect()
}

/// Advance a select index by `delta`, wrapping around both ends.
/// An empty option list stays at 0.
fn cycle_deck_index(index: usize, delta: i32, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    (index as i32 + delta).rem_euclid(len as i32) as usize
}

/// Build the MODIFY form fields for a proposed call. The AddCard deck
/// is a select over the existing `deck_names`: a proposed deck that is
/// not among them is prepended and preselected, preserving its value
/// (execution still fails deck-not-found downstream, as before) instead
/// of silently switching decks.
fn modify_fields_for_call(call: &ToolCall, deck_names: &[String]) -> Vec<ModifyField> {
    let pairs = form_fields_for_call(call);
    let deck_name = match call {
        ToolCall::AddDeck(_) => String::new(),
        ToolCall::AddCard(args) => args.deck_name.clone(),
        ToolCall::SetCardTags(args) => args.deck_name.clone(),
        ToolCall::UpdateDeckDescription(args) => args.deck_name.clone(),
    };
    match call {
        ToolCall::AddDeck(_) => pairs
            .into_iter()
            .map(|(label, value)| ModifyField::text_field(&label, &value))
            .collect(),
        ToolCall::AddCard(_) | ToolCall::SetCardTags(_) | ToolCall::UpdateDeckDescription(_) => {
            let mut options = deck_names.to_vec();
            if !deck_name.is_empty() && !options.contains(&deck_name) {
                options.insert(0, deck_name.clone());
            }
            if options.is_empty() {
                options.push(deck_name.clone());
            }
            let index = options
                .iter()
                .position(|name| name == &deck_name)
                .unwrap_or(0);
            let mut fields = vec![ModifyField {
                label: "Deck".to_string(),
                kind: ModifyFieldKind::Select { options, index },
            }];
            for (label, value) in pairs.into_iter().skip(1) {
                fields.push(ModifyField::text_field(&label, &value));
            }
            fields
        }
    }
}

/// Rebuild a call of `original`'s variant from MODIFY form `values`
/// (one per field, in [`form_fields_for_call`] order). Values are
/// trimmed; a wrong count or any empty non-Tags field is an error.
/// The Tags field may be empty (no tags).
fn tool_call_from_fields(original: &ToolCall, values: &[String]) -> Result<ToolCall, String> {
    let trimmed: Vec<&str> = values.iter().map(|value| value.trim()).collect();
    match original {
        ToolCall::AddDeck(_) => {
            if trimmed.len() != 2 || trimmed.iter().any(|value| value.is_empty()) {
                return Err("all fields are required".to_string());
            }
            Ok(ToolCall::AddDeck(AddDeckArgs {
                name: trimmed[0].to_string(),
                description: trimmed[1].to_string(),
            }))
        }
        ToolCall::AddCard(_) => {
            if trimmed.len() != 4 {
                return Err("expected 4 fields".to_string());
            }
            if trimmed[..3].iter().any(|value| value.is_empty()) {
                return Err("all fields are required".to_string());
            }
            Ok(ToolCall::AddCard(AddCardArgs {
                deck_name: trimmed[0].to_string(),
                front: trimmed[1].to_string(),
                back: trimmed[2].to_string(),
                tags: parse_tag_values(trimmed[3])?,
            }))
        }
        ToolCall::SetCardTags(_) => {
            if trimmed.len() != 3 {
                return Err("expected 3 fields".to_string());
            }
            if trimmed[..2].iter().any(|value| value.is_empty()) {
                return Err("all fields are required".to_string());
            }
            Ok(ToolCall::SetCardTags(SetCardTagsArgs {
                deck_name: trimmed[0].to_string(),
                front: trimmed[1].to_string(),
                tags: parse_tag_values(trimmed[2])?,
            }))
        }
        ToolCall::UpdateDeckDescription(_) => {
            if trimmed.len() != 2 {
                return Err("expected 2 fields".to_string());
            }
            if trimmed[0].is_empty() {
                return Err("all fields are required".to_string());
            }
            // Description may legitimately be empty (clears it).
            Ok(ToolCall::UpdateDeckDescription(UpdateDeckDescriptionArgs {
                deck_name: trimmed[0].to_string(),
                description: trimmed[1].to_string(),
            }))
        }
    }
}

/// Build the UI card for a due row; `Card.id` carries the row UUID so the
/// chat bubble and the review write reference the same card.
fn card_from_due(card: &DueCard) -> Card {
    Card {
        id: card.id.to_string(),
        front: Text::from(card.front.clone()),
        back: Text::from(card.back.clone()),
    }
}

/// Longest error chain shown in an info bubble.
const MAX_ERROR_CHARS: usize = 600;

/// The one info bubble posted when the database becomes unreachable
/// mid-session and the reconnect attempt fails; DB work no-ops until the
/// example is restarted. Kept short — no raw tokio-postgres error chains.
const DB_CONNECTION_LOST: &str = "Database connection lost — restart the example to reconnect.";

/// Map a UI rating to its review-row rating code (1..=4, matching the SQL
/// `plan_review`/`apply_review_push` semantics).
fn map_rating(rating: Rating) -> i16 {
    match rating {
        Rating::Again => 1,
        Rating::Hard => 2,
        Rating::Good => 3,
        Rating::Easy => 4,
    }
}

/// Error text for an info bubble, truncated to [`MAX_ERROR_CHARS`] chars.
fn truncate_error(err: &anyhow::Error) -> String {
    format!("{err:#}").chars().take(MAX_ERROR_CHARS).collect()
}

/// The deck status bar as one contiguous segmented bar: one chip per
/// bucket count — the shared next-review red/yellow/green by bucket
/// (due-now is "soon", the 6h window is "later today", reviewed-recently
/// closes with the day-plus green) — black bold on the light backgrounds,
/// each chip carrying two spaces of padding inside its colored span and
/// the segments directly adjacent, with no separator span between them.
/// When nothing is due now but something is scheduled ahead, a fourth
/// chip says when the deck resumes, worded and colored by the same
/// card.rs thresholds. Colors apply by bucket identity regardless of
/// count, zero included.
/// (max, avg) expected cards per day over a forecast's horizon.
fn workload_summary(forecast: &[DayForecast]) -> (f64, f64) {
    let max = forecast
        .iter()
        .map(|day| day.expected_cards)
        .fold(0.0, f64::max);
    let avg = if forecast.is_empty() {
        0.0
    } else {
        forecast.iter().map(|day| day.expected_cards).sum::<f64>() / forecast.len() as f64
    };
    (max, avg)
}

fn status_line(
    status: &DeckReviewStatus,
    now: DateTime<Utc>,
    forecast: Option<&[DayForecast]>,
) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = [
        (
            SOON_COLOR,
            format!("  Due now: {}  ", status.immediate_count),
        ),
        (
            TODAY_COLOR,
            format!("  Due ≤6h: {}  ", status.due_within_window_count),
        ),
        (
            LATER_COLOR,
            format!("  Reviewed <6h ago: {}  ", status.recently_reviewed_count),
        ),
    ]
    .into_iter()
    .map(|(color, text)| {
        Span::styled(
            text,
            Style::new()
                .bg(color)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        )
    })
    .collect();
    // Completed deck with a scheduled next card: the resume time.
    if status.immediate_count == 0 {
        if let Some(next_due_at) = status.next_due_at {
            let days_until = (next_due_at - now).num_seconds() as f64 / 86400.0;
            spans.push(Span::styled(
                format!(
                    "  Next card due in {}  ",
                    format_review_interval(days_until)
                ),
                Style::new()
                    .bg(next_review_color(days_until))
                    .fg(Color::Black)
                    .add_modifier(Modifier::BOLD),
            ));
        }
    }
    if let Some(forecast) = forecast.filter(|forecast| !forecast.is_empty()) {
        let (max, avg) = workload_summary(forecast);
        spans.push(Span::raw(format!(
            "  {}d outlook: max {}/day · avg {}/day  ",
            forecast.len(),
            max.ceil() as i64,
            avg.ceil() as i64
        )));
    }
    Line::from(spans)
}

/// Pinned boxed future for one session call: `Handle::block_on` runs it
/// without requiring `Send`.
type SessionFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

/// Outcome of a database call attempted through [`App::db_with_retry`].
enum DbOutcome<T> {
    /// The call succeeded, on the first try or after a reconnect.
    Success(T),
    /// The reconnect itself failed: [`App::db_down`] is latched and the
    /// single connection-lost notice was posted; the caller just stops.
    Down,
    /// The call still failed on a live (reconnected) session: a
    /// non-connection error, reported as before with a truncated bubble.
    Failed(anyhow::Error),
}

impl App {
    fn build_app(
        db: DbSession,
        handle: Handle,
        deck_id: Uuid,
        temp_db_url: String,
        active_deck: Option<Deck>,
    ) -> Self {
        let mut history = ChatHistory::new([Message::new_assistant(GREETING.to_string())]);
        history.scroll_to_bottom();
        let mut app = Self {
            history,
            input: ChatInput::default(),
            mode: Mode::Waiting,
            db,
            handle,
            temp_db_url,
            db_down: false,
            deck_id,
            active_deck,
            current: None,
            card_shown_at: Instant::now(),
            pending_review_id: Uuid::nil(),
            decks: Vec::new(),
            dialog: None,
            study_filter: StudyFilter::default(),
            status: None,
            forecast: None,
            timing: ReviewTiming::default(),
            agent_stream: None,
            pending_submits: VecDeque::new(),
            awaiting: None,
            agent_history: Vec::new(),
            edit_fields: Vec::new(),
            deck_form: None,
            edit_focus: 0,
        };
        app.refresh_decks();
        // Session context snapshot, pushed once before any turn: all
        // known decks plus the active deck's cards.
        if let Some(active) = app.active_deck.clone() {
            let cards = app
                .handle
                .block_on(app.db.list_cards_in_deck(active.id))
                .unwrap_or_default();
            let context = build_session_context(&app.decks, &active, &cards);
            app.agent_history.push(RigMessage::system(context));
        }
        if let Some(active) = app.active_deck.clone() {
            app.study_filter.deck_ids = vec![active.id];
        }
        app.push_next_card();
        app
    }

    /// Run one database call, retrying it once through a fresh connection
    /// when it fails. `op` receives the session to run against, so the retry
    /// runs against the replacement session after a successful reconnect.
    ///
    /// - first-try or retry success → [`DbOutcome::Success`]
    /// - reconnect fails (server unreachable) → [`DbOutcome::Down`]:
    ///   `db_down` is latched and the single notice is posted
    /// - the retry fails on the reconnected session → [`DbOutcome::Failed`]:
    ///   a non-connection error, reported as before
    fn db_with_retry<T>(
        &mut self,
        op: impl for<'a> Fn(&'a mut DbSession) -> SessionFuture<'a, Result<T>>,
    ) -> DbOutcome<T> {
        if let Ok(value) = self.handle.block_on(op(&mut self.db)) {
            return DbOutcome::Success(value);
        }
        // Exactly one reconnect attempt; failure means the server is gone.
        if !self.reconnect_db() {
            self.latch_db_down();
            return DbOutcome::Down;
        }
        // The server answered, so retry the call once on the fresh session.
        match self.handle.block_on(op(&mut self.db)) {
            Ok(value) => DbOutcome::Success(value),
            Err(err) => DbOutcome::Failed(err),
        }
    }

    /// Try one reconnect to the temp database; on success the fresh session
    /// replaces the dropped one. The URL carries credentials and is never
    /// printed.
    fn reconnect_db(&mut self) -> bool {
        match self.handle.block_on(DbSession::connect(&self.temp_db_url)) {
            Ok(db) => {
                self.db = db;
                true
            }
            Err(_) => false,
        }
    }

    /// Latch the database as down and post the single connection-lost
    /// notice. Idempotent, so a latched app can never re-post it.
    fn latch_db_down(&mut self) {
        if self.db_down {
            return;
        }
        self.db_down = true;
        self.history
            .push_info_message(String::from(DB_CONNECTION_LOST));
    }

    /// Load the next due card from the database and push its review bubble,
    /// returning whether one was shown. An empty due queue clears the
    /// current card and returns false with no bubble — the status line
    /// carries the counts, and the caller settles the mode (a deck pick
    /// lands in Waiting; Space in Waiting just stays there silently). A
    /// dropped connection gets one reconnect+retry; a failing reconnect
    /// latches `db_down`, after which this is a no-op returning false.
    fn push_next_card(&mut self) -> bool {
        if self.db_down {
            return false;
        }
        let deck_ids = self.study_filter.deck_ids.clone();
        let tag_filter = self.study_filter.tag_filter.clone();
        let card = match self.db_with_retry(|db| {
            let deck_ids = deck_ids.clone();
            let tag_filter = tag_filter.clone();
            Box::pin(async move { db.next_due_card_filtered(&deck_ids, &tag_filter).await })
        }) {
            DbOutcome::Success(card) => card,
            DbOutcome::Down => return false,
            DbOutcome::Failed(err) => {
                self.history.push_info_message(format!(
                    "Could not load the next card: {}",
                    truncate_error(&err)
                ));
                return false;
            }
        };
        match card {
            Some(card) => {
                self.current = Some(card.clone());
                self.card_shown_at = Instant::now();
                self.pending_review_id = Uuid::new_v4();
                self.history.push_card_review(CardReviewState {
                    card: card_from_due(&card),
                    phase: CardReviewPhase::Prompting,
                    next_interval_days: None,
                });
                self.mode = Mode::Review;
                self.refresh_status();
                true
            }
            None => {
                self.current = None;
                self.pending_review_id = Uuid::nil();
                self.refresh_status();
                false
            }
        }
    }

    /// Refresh the deck status counts for the status line. A latched-down
    /// database returns early and keeps the last counts on screen; a failed
    /// refresh also keeps them silently — the status line is auxiliary and
    /// must not post a bubble after every card or grade.
    fn refresh_status(&mut self) {
        if self.db_down {
            return;
        }
        let deck_ids = self.study_filter.deck_ids.clone();
        let tag_filter = self.study_filter.tag_filter.clone();
        let profile = self.timing.profile.clone();
        match self.db_with_retry(|db| {
            let deck_ids = deck_ids.clone();
            let tag_filter = tag_filter.clone();
            let profile = profile.clone();
            Box::pin(async move {
                db.deck_review_status_filtered(&deck_ids, &tag_filter, &profile)
                    .await
            })
        }) {
            DbOutcome::Success(status) => self.status = Some(status),
            DbOutcome::Down => {}
            DbOutcome::Failed(_) => {}
        }
        let days = self.timing.forecast_days as i32;
        match self.db_with_retry(|db| {
            let deck_ids = deck_ids.clone();
            let tag_filter = tag_filter.clone();
            let profile = profile.clone();
            Box::pin(async move {
                db.deck_workload_forecast(&deck_ids, &tag_filter, &profile, days)
                    .await
            })
        }) {
            DbOutcome::Success(forecast) => self.forecast = Some(forecast),
            DbOutcome::Down => {}
            DbOutcome::Failed(_) => {}
        }
    }

    /// Grade the shown card: plan the interval/ease in SQL, write the review
    /// row, then flip the bubble to its graded phase carrying the planned
    /// interval (shown on its rating line). A dropped connection
    /// gets one reconnect+retry per call — the plan is read-only, and the
    /// write replays the same pending review id so `apply_review_push` stays
    /// idempotent. A failing reconnect latches `db_down` (grading no-ops
    /// afterwards); any other failure posts an info bubble with the
    /// truncated error and keeps the card in review, so a retry reuses the
    /// same pending review id with a fresh plan and duration.
    fn grade_current(&mut self, rating: Rating) {
        if self.db_down {
            return;
        }
        let Some(card) = self.current.clone() else {
            return;
        };
        let code = map_rating(rating);
        let card_id = card.id;
        let profile = self.timing.profile.clone();
        let plan = match self.db_with_retry(|db| {
            let profile = profile.clone();
            Box::pin(async move { db.plan_review(card_id, code, &profile).await })
        }) {
            DbOutcome::Success(plan) => plan,
            DbOutcome::Down => return,
            DbOutcome::Failed(err) => {
                self.history
                    .push_info_message(format!("Could not plan review: {}", truncate_error(&err)));
                return;
            }
        };
        let review = ReviewInput {
            review_id: self.pending_review_id,
            card_id: card.id,
            reviewed_at: Utc::now(),
            rating: code,
            requested_retention: 0.9,
            interval_before: card.interval_days,
            interval_after: plan.interval_after,
            ease_before: card.ease_factor,
            ease_after: plan.ease_after,
            stability_before: None,
            stability_after: None,
            difficulty_before: None,
            difficulty_after: None,
            duration_ms: self
                .card_shown_at
                .elapsed()
                .as_millis()
                .min(i32::MAX as u128) as i32,
            metadata: json!({ "source": "card_review" }),
            origin_node_id: Some(Uuid::nil()),
        };
        match self.db_with_retry(|db| {
            let review = review.clone();
            Box::pin(async move { db.push_review(review).await })
        }) {
            DbOutcome::Success(_) => {}
            DbOutcome::Down => return,
            DbOutcome::Failed(err) => {
                self.history
                    .push_info_message(format!("Failed to save review: {}", truncate_error(&err)));
                return;
            }
        }
        if !self.history.grade_current_card(rating, plan.interval_after) {
            return;
        }
        self.agent_history.push(RigMessage::system(format!(
            "Studied card — front: \"{}\", back: \"{}\", grade: {}",
            card.front,
            card.back,
            rating.label()
        )));
        self.mode = Mode::Waiting;
        self.refresh_status();
    }

    fn enter_help(&mut self) {
        if self.mode == Mode::CardHelp {
            return;
        }
        self.mode = Mode::CardHelp;
        self.history.push_assistant_message(HELP_TEXT.to_string());
    }

    fn enter_ask(&mut self) {
        if self.mode != Mode::Ask {
            self.mode = Mode::Ask;
            self.history.push_assistant_message(ASK_TEXT.to_string());
        }
        self.start_next_pending();
    }

    /// Open the study checklist: decks (active/current filter checked)
    /// plus one column per tag key that has at least one value, all
    /// values unchecked. Tag axes and values come from the database.
    fn open_study_dialog(&mut self) {
        if self.db_down {
            // Database already latched down: skip the queries rather
            // than posting another error bubble.
            return;
        }
        let decks = match self.handle.block_on(self.db.list_decks()) {
            Ok(decks) => decks,
            Err(err) => {
                self.history
                    .push_info_message(format!("Could not list decks: {err:#}"));
                return;
            }
        };
        let keys = self
            .handle
            .block_on(self.db.list_tag_keys())
            .unwrap_or_default();
        let tags = self
            .handle
            .block_on(self.db.list_tags())
            .unwrap_or_default();
        let axes: Vec<TagAxisState> = keys
            .iter()
            .filter_map(|key| {
                let values: Vec<String> = tags
                    .iter()
                    .filter(|tag| tag.key_name == key.name)
                    .map(|tag| tag.name.clone())
                    .collect();
                if values.is_empty() {
                    // Keys without values get no column (nothing to toggle).
                    None
                } else {
                    let selected = vec![false; values.len()];
                    Some(TagAxisState {
                        key: key.name.clone(),
                        values,
                        selected,
                    })
                }
            })
            .collect();
        let deck_selected = decks
            .iter()
            .map(|deck| {
                !self.study_filter.deck_ids.is_empty()
                    && self.study_filter.deck_ids.contains(&deck.id)
            })
            .collect();
        self.decks.clone_from(&decks);
        self.dialog = Some(StudyDialog {
            decks,
            deck_selected,
            axes,
            column: 0,
            cursor: 0,
        });
    }

    /// Start studying with the checklist selection: adopt the filter,
    /// sync the active deck + context note, then draw the next card.
    /// Exactly one deck selected makes it active (with the pick-style
    /// context note); zero (all decks) or several leaves no active deck
    /// and queues a filter note instead.
    fn start_study(&mut self) {
        let Some(dialog) = self.dialog.take() else {
            return;
        };
        let filter = StudyFilter {
            deck_ids: selected_deck_ids(&dialog.decks, &dialog.deck_selected),
            tag_filter: build_tag_filter(&dialog.axes),
        };
        self.study_filter = filter;
        let selected_decks: Vec<Deck> = dialog
            .decks
            .iter()
            .zip(&dialog.deck_selected)
            .filter(|(_, selected)| **selected)
            .map(|(deck, _)| deck.clone())
            .collect();
        if selected_decks.len() == 1 {
            let deck = &selected_decks[0];
            self.deck_id = deck.id;
            self.active_deck = Some(deck.clone());
            // Queue the switched deck's context (name, description, cards)
            // for the next request, so the model always knows the active
            // deck's contents without ids or timestamps.
            let note = match self.handle.block_on(self.db.list_cards_in_deck(deck.id)) {
                Ok(cards) => format!(
                    "Active deck changed to {} ({}). Cards in this deck:\n{}",
                    deck.name,
                    deck.description,
                    cards_section(&cards)
                ),
                Err(_) => format!(
                    "Active deck changed to {} ({}).",
                    deck.name, deck.description
                ),
            };
            self.agent_history.push(RigMessage::system(note));
        } else {
            self.active_deck = None;
            let deck_names = if selected_decks.is_empty() {
                "all".to_string()
            } else {
                selected_decks
                    .iter()
                    .map(|deck| deck.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            self.agent_history.push(RigMessage::system(format!(
                "Study session filter: decks {deck_names}; tags {}. Cards will be drawn only from matching cards.",
                tag_filter_summary(&dialog.axes)
            )));
        }
        if !self.push_next_card() {
            self.mode = Mode::Waiting;
        }
    }

    /// Refresh the cached deck list from the database (picker + system
    /// prompt source). Keeps the cached list on any failure; a dropped
    /// connection latches through the usual retry path.
    fn refresh_decks(&mut self) {
        if self.db_down {
            return;
        }
        match self.db_with_retry(|db| Box::pin(async move { db.list_decks().await })) {
            DbOutcome::Success(decks) => self.decks = decks,
            DbOutcome::Down | DbOutcome::Failed(_) => {}
        }
    }

    /// Build the per-turn system prompt: the active deck plus the
    /// optional CardHelp card context. The conversation itself travels
    /// as Rig history (`agent_history`), adopted from each run's
    /// `full_history`.
    fn turn_system_prompt(
        &self,
        card_context: Option<&(String, String)>,
        recommend_next: bool,
    ) -> String {
        let card = card_context.map(|(front, back)| Card {
            id: String::new(),
            front: Text::from(front.clone()),
            back: Text::from(back.clone()),
        });
        build_system_prompt(self.active_deck.as_ref(), card.as_ref(), recommend_next)
    }

    fn submit_input(&mut self) {
        let lines = self.input.take();
        let question = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        if question.trim().is_empty() {
            return;
        }
        let card_context = if self.mode == Mode::CardHelp {
            self.current
                .as_ref()
                .map(|card| (card.front.clone(), card.back.clone()))
        } else {
            None
        };
        // While a turn streams or a proposal awaits, the input stays
        // visible but submits queue: the input clears now, the user bubble
        // pushes only when the queued turn actually starts. The prompt
        // text itself is carried by the Rig run (its `full_history`
        // adopts it on Done/Abandoned), never pushed here.
        if self.agent_busy() {
            self.pending_submits.push_back(PendingSubmit {
                user_text: question,
                card_context,
            });
            return;
        }
        if self.mode == Mode::CardHelp {
            self.ask_question_about_current_card(Text::from(question.clone()));
        } else {
            self.history.submit_user_message(lines);
        }
        let system = self.turn_system_prompt(card_context.as_ref(), false);
        if !self.begin_rig_turn(system, question, card_context) {
            self.start_next_pending();
        }
    }

    /// Push a quoted iMessage-style reply about the card under review.
    fn ask_question_about_current_card(&mut self, question: Text<'static>) {
        match self.current.clone() {
            Some(card) => self
                .history
                .push_card_question(card_from_due(&card), question),
            None => self
                .history
                .push_info_message(String::from("No card is under review right now.")),
        }
    }

    /// Whether an agent turn is in flight or a proposal awaits a decision:
    /// new submits queue instead of starting their own turn.
    fn agent_busy(&self) -> bool {
        self.agent_stream.is_some() || self.awaiting.is_some()
    }

    /// Start one Rig turn: pushes the streaming bubble and spawns
    /// the producer thread owning a single `RigDriver` run for this
    /// user prompt (all tool/suggest rounds inside it). When the
    /// provider is not configured, posts an info bubble instead,
    /// restores the prompt into `agent_history` for resend, and
    /// returns false.
    fn begin_rig_turn(
        &mut self,
        system: String,
        user_text: String,
        card_context: Option<(String, String)>,
    ) -> bool {
        let config = match ProviderConfig::from_env() {
            Ok(config) => config,
            Err(message) => {
                self.history.push_info_message(message);
                self.agent_history.push(RigMessage::user(user_text));
                return false;
            }
        };
        self.spawn_rig_turn(config, system, user_text, card_context);
        true
    }

    /// Push the streaming bubble and spawn the producer thread. The
    /// history snapshot is cloned here; the run's completed
    /// `full_history` replaces `agent_history` wholesale on
    /// Done/Abandoned.
    fn spawn_rig_turn(
        &mut self,
        config: ProviderConfig,
        system: String,
        user_text: String,
        card_context: Option<(String, String)>,
    ) {
        let (tx, rx) = mpsc::channel();
        spawn_rig_turn_thread(
            config,
            system,
            user_text.clone(),
            self.agent_history.clone(),
            tx,
        );
        let id = self.history.push_streaming_message();
        self.agent_stream = Some(AgentStream {
            id,
            rx,
            card_context,
            user_text,
        });
    }

    /// Drain the producer's channel into the streaming bubble: text
    /// appends; a tool-call batch finishes the bubble and opens the
    /// approval dialogue (the producer stays blocked on the batch's
    /// reply oneshot — held in `awaiting` — until every proposal in it
    /// resolves); Done/Adopted adopt the run's `full_history` into
    /// `agent_history`; an error fails the bubble and restores the
    /// turn's prompt into `agent_history` for resend.
    fn tick_agent(&mut self) {
        let Some(stream) = self.agent_stream.take() else {
            return;
        };
        let AgentStream {
            id,
            rx,
            card_context,
            user_text,
        } = stream;
        loop {
            match rx.try_recv() {
                Ok(AgentEvent::Text(chunk)) => {
                    self.history.append_to_streaming(id, &chunk);
                }
                Ok(AgentEvent::ToolCalls { calls, reply }) => {
                    self.history.finish_streaming(id);
                    let mut calls = calls.into_iter();
                    let current = calls.next().expect("non-empty tool calls");
                    let proposal_id = self.history.push_tool_proposal(current.call.clone());
                    self.awaiting = Some(AwaitingProposal {
                        proposal_id,
                        current,
                        queue: calls.collect(),
                        results: Vec::new(),
                        approved: None,
                        reply: Some(reply),
                    });
                    self.agent_stream = Some(AgentStream {
                        id,
                        rx,
                        card_context,
                        user_text,
                    });
                    self.mode = Mode::Approving;
                    return;
                }
                Ok(AgentEvent::Done { history }) => {
                    self.agent_history = history;
                    self.history.finish_streaming(id);
                    self.awaiting = None;
                    self.mode = Mode::Ask;
                    self.start_next_pending();
                    return;
                }
                Ok(AgentEvent::Abandoned { history }) => {
                    self.agent_history = history;
                    self.history.finish_streaming(id);
                    self.awaiting = None;
                    // The producer has released the run: only now may a
                    // queued submit start its own run — unless the UI
                    // already moved on to Review/Waiting via a Continue
                    // choice, in which case the queue waits for Esc->Ask.
                    if self.mode == Mode::Ask {
                        self.start_next_pending();
                    }
                    return;
                }
                Ok(AgentEvent::Error(message)) => {
                    self.history.fail_streaming(id, message);
                    self.agent_history.push(RigMessage::user(user_text));
                    self.awaiting = None;
                    self.mode = Mode::Ask;
                    self.start_next_pending();
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    self.agent_stream = Some(AgentStream {
                        id,
                        rx,
                        card_context,
                        user_text,
                    });
                    return;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.history.finish_streaming(id);
                    self.agent_history.push(RigMessage::user(user_text));
                    self.awaiting = None;
                    self.mode = Mode::Ask;
                    self.start_next_pending();
                    return;
                }
            }
        }
    }

    /// Start the oldest queued submit when the agent is idle: its user
    /// bubble pushes now (only then — queued submits show no bubble while
    /// waiting) and its turn begins. A queued CardHelp submit loses its
    /// card-quote context here (the bubble is a plain Ask-style user
    /// message) though its stored system prompt still carries the card.
    /// A submit whose turn cannot start (provider unconfigured) has
    /// already posted its info bubble, so draining continues.
    fn start_next_pending(&mut self) {
        if self.agent_busy() {
            return;
        }
        while let Some(submit) = self.pending_submits.pop_front() {
            self.history
                .submit_user_message(vec![Line::from(submit.user_text.clone())]);
            let system = self.turn_system_prompt(submit.card_context.as_ref(), false);
            if self.begin_rig_turn(system, submit.user_text, submit.card_context) {
                return;
            }
        }
    }

    /// Run one approved call against the database, returning the summary
    /// line the proposal bubble shows (and the follow-up turn reports).
    fn execute_proposal(&self, call: &ToolCall) -> Result<String> {
        self.handle.block_on(execute_tool_call(&self.db, call))
    }

    /// Execute `call` and resolve its proposal bubble (approved/modified
    /// on success, failed on error). A success does NOT spawn the agent
    /// follow-up turn: it pushes the post-action prompt and keeps the
    /// awaiting context (with the tool result) for a possible Suggest
    /// follow-up. A failure returns silently to Ask and drains the
    /// submit queue.
    fn run_approved_call(
        &mut self,
        mut awaiting: AwaitingProposal,
        call: ToolCall,
        modified: bool,
    ) {
        // The executed call (possibly the modified edit) is what gets
        // recorded in the exchange.
        awaiting.current = PendingToolCall {
            id: awaiting.current.id.clone(),
            call: call.clone(),
        };
        match self.execute_proposal(&call) {
            Ok(summary) => {
                if let ToolCall::UpdateDeckDescription(args) = &call {
                    let is_active = self
                        .active_deck
                        .as_ref()
                        .is_some_and(|active| active.name == args.deck_name);
                    if is_active {
                        if let Some(active) = self.active_deck.as_mut() {
                            active.description.clone_from(&args.description);
                        }
                    }
                }
                let outcome = if modified {
                    ProposalOutcome::Modified {
                        summary: summary.clone(),
                    }
                } else {
                    ProposalOutcome::Approved {
                        summary: summary.clone(),
                    }
                };
                self.resolve_current_proposal(
                    awaiting,
                    outcome,
                    summary.clone(),
                    Some((summary, call)),
                );
            }
            Err(err) => {
                let summary = truncate_error(&err);
                let result = format!("Tool execution failed: {summary}");
                self.resolve_current_proposal(
                    awaiting,
                    ProposalOutcome::Failed { summary },
                    result,
                    None,
                );
            }
        }
    }

    /// Common tail for every resolution of the proposal currently on
    /// screen (approved/modified/failed/rejected): resolves its bubble
    /// with `outcome`, records `(call, result)` in the awaiting results,
    /// then either proposes the next queued call immediately (no DONE
    /// prompt yet) or, with the queue drained, settles: DONE
    /// post-action prompt (batch reply held) when anything was
    /// approved, otherwise the batch is answered `Continue` at once
    /// and the producer's Abandoned event drains the submit queue.
    fn resolve_current_proposal(
        &mut self,
        mut awaiting: AwaitingProposal,
        outcome: ProposalOutcome,
        result: String,
        approved_summary: Option<(String, ToolCall)>,
    ) {
        self.history
            .resolve_tool_proposal(awaiting.proposal_id, outcome);
        if let Some(approved) = approved_summary {
            awaiting.approved = Some(approved);
        }
        awaiting.results.push((awaiting.current.clone(), result));
        if let Some(next) = awaiting.queue.pop_front() {
            let proposal_id = self.history.push_tool_proposal(next.call.clone());
            awaiting.proposal_id = proposal_id;
            awaiting.current = next;
            self.awaiting = Some(awaiting);
            self.mode = Mode::Approving;
            return;
        }
        match awaiting.approved.clone() {
            Some((summary, call)) => {
                let suggest_label = match &call {
                    ToolCall::AddCard(_) | ToolCall::SetCardTags(_) => "SUGGEST ANOTHER CARD",
                    ToolCall::AddDeck(_) | ToolCall::UpdateDeckDescription(_) => {
                        "SUGGEST ANOTHER ACTION"
                    }
                };
                self.history.push_continue_prompt(summary, suggest_label);
                self.awaiting = Some(awaiting);
                self.mode = Mode::PostApproval;
            }
            None => {
                // Nothing approved: answer the paused batch now. The
                // producer records the results into the run history and
                // abandons the run; its Abandoned event adopts that
                // history, clears the stream, and only then drains the
                // submit queue (no second producer can start early).
                let mut awaiting = awaiting;
                if let Some(reply) = awaiting.reply.take() {
                    let decision = BatchDecision::from_results(&mut awaiting.results, false);
                    let _ = reply.send(decision);
                }
                self.awaiting = None;
                self.mode = Mode::Ask;
            }
        }
    }

    /// Act on the dialogue's `choice` for the awaiting proposal: YES runs
    /// the call as proposed, NO rejects it, MODIFY drops into the editing
    /// input prefilled with the call's arguments (`name | description` for
    /// a deck, `deck_name | front | back` for a card).
    fn activate_proposal(&mut self, choice: ProposalChoice) {
        match choice {
            ProposalChoice::Modify => {
                let Some(awaiting) = self.awaiting.as_ref() else {
                    return;
                };
                let proposal_id = awaiting.proposal_id;
                let deck_names: Vec<String> =
                    self.decks.iter().map(|deck| deck.name.clone()).collect();
                self.edit_fields = modify_fields_for_call(&awaiting.current.call, &deck_names);
                self.edit_focus = 0;
                self.history
                    .set_proposal_selection(proposal_id, ProposalChoice::Modify);
                self.mode = Mode::EditingProposal;
            }
            ProposalChoice::Yes => {
                let Some(awaiting) = self.awaiting.take() else {
                    return;
                };
                let call = awaiting.current.call.clone();
                self.run_approved_call(awaiting, call, false);
            }
            ProposalChoice::No => {
                let Some(awaiting) = self.awaiting.take() else {
                    return;
                };
                self.resolve_current_proposal(
                    awaiting,
                    ProposalOutcome::Rejected,
                    "The user rejected this action. Do not retry it; respond briefly.".to_string(),
                    None,
                );
            }
        }
    }

    /// Submit the MODIFY form: rebuild the call from the field values
    /// and run it as an approval. An invalid form (any empty field)
    /// posts an info bubble, focuses the first empty field, and stays
    /// in `EditingProposal` (values are read non-destructively, so the
    /// form is untouched on error).
    fn submit_edit_form(&mut self) {
        if self.edit_fields.is_empty() {
            return;
        }
        let values = field_values(&self.edit_fields);
        let Some(original) = self
            .awaiting
            .as_ref()
            .map(|awaiting| awaiting.current.call.clone())
        else {
            return;
        };
        match tool_call_from_fields(&original, &values) {
            Ok(call) => {
                let Some(awaiting) = self.awaiting.take() else {
                    return;
                };
                self.edit_fields.clear();
                self.edit_focus = 0;
                self.run_approved_call(awaiting, call, true);
            }
            Err(_) => {
                self.edit_focus = values
                    .iter()
                    .position(|value| value.trim().is_empty())
                    .unwrap_or(0);
                self.history.push_info_message(
                    "All fields are required to modify this action.".to_string(),
                );
            }
        }
    }

    /// Handle a key event. Returns true when the app should quit.
    fn handle_key(&mut self, key: event::KeyEvent) -> bool {
        if (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('d'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return true;
        }
        if self.dialog.is_some() {
            enum DialogAction {
                None,
                StartStudy,
                CreateDeck,
                EditDeck(Deck),
                Close,
            }
            let action = {
                let dialog = self.dialog.as_mut().expect("dialog checked open");
                let columns = 1 + dialog.axes.len();
                let clamp_cursor = |dialog: &mut StudyDialog| {
                    let max = dialog_rows(dialog, dialog.column).saturating_sub(1);
                    dialog.cursor = dialog.cursor.min(max);
                };
                match key.code {
                    KeyCode::Up => {
                        dialog.cursor = dialog.cursor.saturating_sub(1);
                        DialogAction::None
                    }
                    KeyCode::Down => {
                        let max = dialog_rows(dialog, dialog.column).saturating_sub(1);
                        dialog.cursor = (dialog.cursor + 1).min(max);
                        DialogAction::None
                    }
                    KeyCode::Left => {
                        dialog.column = dialog.column.saturating_sub(1);
                        clamp_cursor(dialog);
                        DialogAction::None
                    }
                    KeyCode::Right | KeyCode::Tab => {
                        dialog.column = (dialog.column + 1) % columns;
                        clamp_cursor(dialog);
                        DialogAction::None
                    }
                    KeyCode::BackTab => {
                        dialog.column = (dialog.column + columns - 1) % columns;
                        clamp_cursor(dialog);
                        DialogAction::None
                    }
                    KeyCode::Char(' ') => {
                        if dialog.column == 0 {
                            if dialog.cursor < dialog.decks.len() {
                                dialog.deck_selected[dialog.cursor] =
                                    !dialog.deck_selected[dialog.cursor];
                            }
                        } else if let Some(axis) = dialog.axes.get_mut(dialog.column - 1) {
                            if dialog.cursor < axis.selected.len() {
                                axis.selected[dialog.cursor] = !axis.selected[dialog.cursor];
                            }
                        }
                        DialogAction::None
                    }
                    KeyCode::Enter => {
                        if dialog.column == 0 && dialog.cursor >= dialog.decks.len() {
                            DialogAction::CreateDeck
                        } else {
                            DialogAction::StartStudy
                        }
                    }
                    KeyCode::Char('e') => {
                        if dialog.column == 0 && dialog.cursor < dialog.decks.len() {
                            DialogAction::EditDeck(dialog.decks[dialog.cursor].clone())
                        } else {
                            DialogAction::None
                        }
                    }
                    KeyCode::Esc => DialogAction::Close,
                    _ => DialogAction::None,
                }
            };
            match action {
                DialogAction::None => {}
                DialogAction::StartStudy => self.start_study(),
                DialogAction::CreateDeck => self.open_create_deck_form(),
                DialogAction::EditDeck(deck) => self.open_edit_deck_form(&deck),
                DialogAction::Close => {
                    self.dialog = None;
                    self.enter_ask();
                }
            }
            return false;
        }
        match self.mode {
            Mode::Review => self.handle_review_key(key),
            Mode::Waiting => self.handle_waiting_key(key),
            Mode::CardHelp => self.handle_text_key(key),
            Mode::Ask => self.handle_text_key(key),
            Mode::Approving => self.handle_approving_key(key),
            Mode::EditingProposal => self.handle_editing_key(key),
            Mode::PostApproval => self.handle_post_approval_key(key),
            Mode::DeckForm => self.handle_deck_form_key(key),
        }
        false
    }

    fn handle_scroll_key(&mut self, key: event::KeyEvent) -> bool {
        match key.code {
            KeyCode::PageUp => {
                self.history.scroll_up(5);
                true
            }
            KeyCode::PageDown => {
                self.history.scroll_down(5);
                true
            }
            _ => false,
        }
    }

    fn handle_review_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char('1') => self.grade_current(Rating::Again),
            KeyCode::Char('2') => self.grade_current(Rating::Hard),
            KeyCode::Char('3') => self.grade_current(Rating::Good),
            KeyCode::Char('4') => self.grade_current(Rating::Easy),
            KeyCode::Char('?') => self.enter_help(),
            KeyCode::Esc => self.enter_ask(),
            _ => {}
        }
    }

    fn handle_waiting_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Char(' ') | KeyCode::Enter => {
                self.push_next_card();
            }
            // A completed deck's Waiting has no card for help to be about.
            KeyCode::Char('?') if self.current.is_some() => self.enter_help(),
            KeyCode::Esc => self.enter_ask(),
            _ => {}
        }
    }

    fn handle_text_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Esc => self.enter_ask(),
            KeyCode::Enter => self.submit_input(),
            KeyCode::Char('/') => self.open_study_dialog(),
            _ => self.input.handle_key(key),
        }
    }

    /// The approval dialogue owns focus while a proposal is pending: arrow
    /// keys cycle the selection and Enter activates it, with `Y`/`N`/`M`
    /// as one-key shortcuts for the three choices. Every other key (many
    /// included) is ignored — the proposal must resolve first. (Ctrl-C/D
    /// still quit, handled before mode dispatch.)
    fn handle_approving_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        let pending = self.history.pending_tool_proposal();
        let Some((proposal_id, _, selection)) = pending else {
            return;
        };
        match key.code {
            KeyCode::Left | KeyCode::Up => {
                self.history
                    .set_proposal_selection(proposal_id, selection.move_prev());
            }
            KeyCode::Right | KeyCode::Down => {
                self.history
                    .set_proposal_selection(proposal_id, selection.move_next());
            }
            KeyCode::Enter => self.activate_proposal(selection),
            KeyCode::Char('y' | 'Y') => self.activate_proposal(ProposalChoice::Yes),
            KeyCode::Char('n' | 'N') => self.activate_proposal(ProposalChoice::No),
            KeyCode::Char('m' | 'M') => self.activate_proposal(ProposalChoice::Modify),
            _ => {}
        }
    }

    /// The post-action prompt owns focus after an approved call ran:
    /// arrows cycle Continue/Suggest, Enter activates, `C`/`S` shortcut.
    /// Every other key (many included) is ignored — queued submits wait
    /// until a later transition back to Ask drains them.
    fn handle_post_approval_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        let Some((prompt_id, selection)) = self.history.pending_continue_prompt() else {
            return;
        };
        match key.code {
            KeyCode::Left | KeyCode::Up => {
                self.history
                    .set_continue_selection(prompt_id, selection.move_prev());
            }
            KeyCode::Right | KeyCode::Down => {
                self.history
                    .set_continue_selection(prompt_id, selection.move_next());
            }
            KeyCode::Enter => self.activate_continue_prompt(prompt_id, selection),
            KeyCode::Char('c' | 'C') => {
                self.activate_continue_prompt(prompt_id, PostActionChoice::ContinueReview)
            }
            KeyCode::Char('s' | 'S') => {
                self.activate_continue_prompt(prompt_id, PostActionChoice::SuggestAnother)
            }
            _ => {}
        }
    }

    /// Act on the post-action prompt's `choice`: Continue answers the
    /// paused batch with `Continue` (the producer records the results
    /// and abandons the run with no further model call; its Abandoned
    /// event later adopts the history and clears the stream) and
    /// silently resumes review. Suggest answers with `Provide` into a
    /// fresh streaming bubble: the same producer/run streams the
    /// follow-up (and may pause at a new batch) in-thread.
    fn activate_continue_prompt(&mut self, prompt_id: MessageId, choice: PostActionChoice) {
        self.history.resolve_continue_prompt(prompt_id, choice);
        match choice {
            PostActionChoice::ContinueReview => {
                if let Some(mut awaiting) = self.awaiting.take() {
                    if let Some(reply) = awaiting.reply.take() {
                        let decision = BatchDecision::from_results(&mut awaiting.results, false);
                        let _ = reply.send(decision);
                    }
                }
                if !self.push_next_card() {
                    self.mode = Mode::Waiting;
                }
            }
            PostActionChoice::SuggestAnother => match self.awaiting.take() {
                Some(mut awaiting) => {
                    let new_id = self.history.push_streaming_message();
                    if let Some(stream) = &mut self.agent_stream {
                        stream.id = new_id;
                    }
                    if let Some(reply) = awaiting.reply.take() {
                        let decision = BatchDecision::from_results(&mut awaiting.results, true);
                        let _ = reply.send(decision);
                    }
                    self.mode = Mode::Ask;
                }
                None => {
                    self.mode = Mode::Ask;
                    self.start_next_pending();
                }
            },
        }
    }

    /// Open the human New-deck form (Name + Description) from the picker.
    fn open_create_deck_form(&mut self) {
        self.dialog = None;
        self.deck_form = Some(DeckFormState {
            kind: DeckFormKind::Create,
            fields: vec![
                ModifyField::text_field("Name", ""),
                ModifyField::text_field("Description", ""),
            ],
            focus: 0,
        });
        self.mode = Mode::DeckForm;
    }

    /// Open the human edit-description form for one deck from the picker.
    fn open_edit_deck_form(&mut self, deck: &Deck) {
        self.dialog = None;
        self.deck_form = Some(DeckFormState {
            kind: DeckFormKind::Edit { deck_id: deck.id },
            fields: vec![ModifyField::text_field("Description", &deck.description)],
            focus: 0,
        });
        self.mode = Mode::DeckForm;
    }

    /// Keys in the human deck form: text editing plus
    /// Tab/Shift-Tab/Up/Down focus movement; Enter submits, Esc returns
    /// to the picker with the selection preserved.
    fn handle_deck_form_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        let Some(form) = self.deck_form.as_mut() else {
            self.mode = Mode::Ask;
            return;
        };
        let field_count = form.fields.len();
        match key.code {
            KeyCode::Esc => {
                self.deck_form = None;
                self.mode = Mode::Ask;
                self.open_study_dialog();
            }
            KeyCode::Enter => self.submit_deck_form(),
            KeyCode::Tab => {
                if field_count > 0 {
                    form.focus = (form.focus + 1) % field_count;
                }
            }
            KeyCode::BackTab => {
                if field_count > 0 {
                    form.focus = (form.focus + field_count - 1) % field_count;
                }
            }
            KeyCode::Down => {
                if field_count > 0 {
                    form.focus = (form.focus + 1) % field_count;
                }
            }
            KeyCode::Up => {
                if field_count > 0 {
                    form.focus = (form.focus + field_count - 1) % field_count;
                }
            }
            _ => {
                if let Some(field) = form.fields.get_mut(form.focus) {
                    if let ModifyFieldKind::Text(input) = &mut field.kind {
                        input.handle_key(key);
                    }
                }
            }
        }
    }

    /// Submit the human deck form. Create validates the name (via
    /// [`validate_new_deck_name`]), creates the deck, makes it active,
    /// queues its context note, and enters it. Edit writes the new
    /// description, syncs the active deck when edited, queues the
    /// update note when active, and returns to the picker.
    fn submit_deck_form(&mut self) {
        let Some(form) = self.deck_form.as_ref() else {
            return;
        };
        let kind = form.kind;
        let values = field_values(&form.fields);
        match kind {
            DeckFormKind::Create => {
                let name = values[0].trim().to_string();
                let description = values[1].trim().to_string();
                if let Err(message) = validate_new_deck_name(&name, &self.decks) {
                    self.history.push_info_message(message);
                    if let Some(form) = self.deck_form.as_mut() {
                        form.focus = 0;
                    }
                    return;
                }
                let created = self
                    .handle
                    .block_on(self.db.create_deck(&name, Some(&description)));
                let deck_id = match created {
                    Ok(id) => id,
                    Err(err) => {
                        self.history.push_info_message(format!(
                            "Could not create deck: {}",
                            truncate_error(&err)
                        ));
                        return;
                    }
                };
                self.refresh_decks();
                let deck = self
                    .decks
                    .iter()
                    .find(|deck| deck.id == deck_id)
                    .cloned()
                    .unwrap_or(Deck {
                        id: deck_id,
                        name: name.clone(),
                        description: description.clone(),
                    });
                self.deck_id = deck.id;
                self.active_deck = Some(deck.clone());
                self.agent_history.push(RigMessage::system(format!(
                    "Active deck changed to {} ({}). Cards in this deck:\n{}",
                    deck.name,
                    deck.description,
                    cards_section(&[])
                )));
                self.deck_form = None;
                if !self.push_next_card() {
                    self.mode = Mode::Waiting;
                }
            }
            DeckFormKind::Edit { deck_id } => {
                let description = values[0].trim().to_string();
                let deck_name = self
                    .decks
                    .iter()
                    .find(|deck| deck.id == deck_id)
                    .map(|deck| deck.name.clone())
                    .unwrap_or_default();
                if let Err(err) = self
                    .handle
                    .block_on(self.db.update_deck_description(deck_id, &description))
                {
                    self.history.push_info_message(format!(
                        "Could not update deck: {}",
                        truncate_error(&err)
                    ));
                    return;
                }
                self.refresh_decks();
                let is_active = self
                    .active_deck
                    .as_ref()
                    .is_some_and(|active| active.id == deck_id);
                if is_active {
                    if let Some(active) = self.active_deck.as_mut() {
                        active.description.clone_from(&description);
                    }
                    self.agent_history.push(RigMessage::system(format!(
                        "Deck '{deck_name}' description updated: {description}"
                    )));
                }
                let position = self.decks.iter().position(|deck| deck.id == deck_id);
                self.deck_form = None;
                self.mode = Mode::Ask;
                self.open_study_dialog();
                if let (Some(dialog), Some(position)) = (self.dialog.as_mut(), position) {
                    dialog.column = 0;
                    dialog.cursor = position;
                }
            }
        }
    }

    /// Editing a proposal's arguments: Esc returns to the dialogue (the
    /// selection stays `Modify`), Enter parses and runs the edit.
    /// Tab/Shift-Tab (and Up/Down on a text field) move field focus;
    /// arrow keys cycle a focused select field; everything else edits
    /// the focused text field.
    fn handle_editing_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        let field_count = self.edit_fields.len();
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Approving;
            }
            KeyCode::Enter => self.submit_edit_form(),
            KeyCode::Tab if field_count > 0 => {
                self.edit_focus = (self.edit_focus + 1) % field_count;
            }
            KeyCode::BackTab if field_count > 0 => {
                self.edit_focus = (self.edit_focus + field_count - 1) % field_count;
            }
            KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right => {
                let is_select = matches!(
                    self.edit_fields
                        .get(self.edit_focus)
                        .map(|field| &field.kind),
                    Some(ModifyFieldKind::Select { .. })
                );
                if is_select {
                    if let Some(field) = self.edit_fields.get_mut(self.edit_focus) {
                        if let ModifyFieldKind::Select { options, index } = &mut field.kind {
                            let delta = match key.code {
                                KeyCode::Up | KeyCode::Right => 1,
                                _ => -1,
                            };
                            *index = cycle_deck_index(*index, delta, options.len());
                        }
                    }
                } else if field_count > 0 && key.code == KeyCode::Down {
                    self.edit_focus = (self.edit_focus + 1) % field_count;
                } else if field_count > 0 && key.code == KeyCode::Up {
                    self.edit_focus = (self.edit_focus + field_count - 1) % field_count;
                } else if let Some(field) = self.edit_fields.get_mut(self.edit_focus) {
                    if let ModifyFieldKind::Text(input) = &mut field.kind {
                        input.handle_key(key);
                    }
                }
            }
            _ => {
                if let Some(field) = self.edit_fields.get_mut(self.edit_focus) {
                    if let ModifyFieldKind::Text(input) = &mut field.kind {
                        input.handle_key(key);
                    }
                }
            }
        }
    }

    fn render(&mut self, frame: &mut Frame) {
        match self.mode {
            Mode::Review | Mode::Waiting => {
                let [history_area, status_area, bottom_area] = Layout::vertical([
                    Constraint::Min(0),
                    Constraint::Length(1),
                    Constraint::Length(3),
                ])
                .areas(frame.area());
                self.history.render(frame, history_area);
                self.render_status_line(frame, status_area);
                self.render_guide_bar(frame, bottom_area);
            }
            Mode::CardHelp | Mode::Ask => {
                let [history_area, bottom_area] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(3)])
                        .areas(frame.area());
                self.history.render(frame, history_area);
                let title = self
                    .active_deck
                    .as_ref()
                    .map(|deck| deck.name.clone())
                    .unwrap_or_else(|| "Input".to_string());
                self.input.render_titled(frame, bottom_area, &title);
            }
            Mode::Approving | Mode::PostApproval => {
                let [history_area, bottom_area] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(3)])
                        .areas(frame.area());
                self.history.render(frame, history_area);
                self.render_guide_bar(frame, bottom_area);
            }
            Mode::EditingProposal => {
                let field_count = self.edit_fields.len().max(1) as u16;
                let [history_area, form_area, guide_area] = Layout::vertical([
                    Constraint::Min(0),
                    Constraint::Length(3 * field_count),
                    Constraint::Length(3),
                ])
                .areas(frame.area());
                self.history.render(frame, history_area);
                for (index, field) in self.edit_fields.iter().enumerate() {
                    let slot = Rect::new(
                        form_area.x,
                        form_area.y + 3 * index as u16,
                        form_area.width,
                        3,
                    );
                    let focused = index == self.edit_focus;
                    let title = if focused {
                        format!("▸ {}", field.label)
                    } else {
                        field.label.clone()
                    };
                    match &field.kind {
                        ModifyFieldKind::Text(input) => {
                            input.render_titled_focused(frame, slot, &title, focused);
                        }
                        ModifyFieldKind::Select { .. } => {
                            let style = if focused {
                                Style::default()
                                    .fg(Color::Yellow)
                                    .add_modifier(Modifier::BOLD)
                            } else {
                                Style::default().fg(Color::Gray)
                            };
                            let block = Block::bordered()
                                .title(title)
                                .border_style(style)
                                .title_style(style);
                            let value = deck_field_value(field);
                            frame.render_widget(
                                Paragraph::new(format!("{value} ▾")).block(block),
                                slot,
                            );
                        }
                    }
                }
                self.render_guide_bar(frame, guide_area);
            }
            Mode::DeckForm => {
                let field_count = self
                    .deck_form
                    .as_ref()
                    .map(|form| form.fields.len())
                    .unwrap_or(0)
                    .max(1) as u16;
                let [history_area, form_area, guide_area] = Layout::vertical([
                    Constraint::Min(0),
                    Constraint::Length(3 * field_count),
                    Constraint::Length(3),
                ])
                .areas(frame.area());
                self.history.render(frame, history_area);
                if let Some(form) = self.deck_form.as_ref() {
                    for (index, field) in form.fields.iter().enumerate() {
                        let slot = Rect::new(
                            form_area.x,
                            form_area.y + 3 * index as u16,
                            form_area.width,
                            3,
                        );
                        let focused = index == form.focus;
                        let title = if focused {
                            format!("▸ {}", field.label)
                        } else {
                            field.label.clone()
                        };
                        if let ModifyFieldKind::Text(input) = &field.kind {
                            input.render_titled_focused(frame, slot, &title, focused);
                        }
                    }
                }
                self.render_guide_bar(frame, guide_area);
            }
        }
        if self.dialog.is_some() {
            self.render_study_dialog(frame);
        }
    }

    /// One-line deck status above the guide bar: due-now / due-within-6h /
    /// reviewed-within-6h counts from the last refresh (zeros before the
    /// first one) as threshold-colored chips, plus the next future due
    /// time when nothing is due now.
    fn render_status_line(&self, frame: &mut Frame, area: Rect) {
        let zeroed = DeckReviewStatus {
            immediate_count: 0,
            due_within_window_count: 0,
            recently_reviewed_count: 0,
            next_due_at: None,
        };
        let status = self.status.as_ref().unwrap_or(&zeroed);
        frame.render_widget(
            Paragraph::new(status_line(status, Utc::now(), self.forecast.as_deref())),
            area,
        );
    }

    fn render_guide_bar(&self, frame: &mut Frame, area: Rect) {
        let (text, title) = match self.mode {
            Mode::Waiting => (GUIDE_WAITING, "Review (graded)"),
            Mode::Approving => (GUIDE_APPROVING, "Tool approval"),
            Mode::PostApproval => (GUIDE_POST_APPROVAL, "Next step"),
            Mode::EditingProposal => (GUIDE_EDITING, "Modify action"),
            Mode::DeckForm => {
                let title = match self.deck_form.as_ref().map(|form| form.kind) {
                    Some(DeckFormKind::Create) => "New deck",
                    _ => "Edit deck description",
                };
                (GUIDE_DECK_FORM, title)
            }
            _ => (GUIDE_REVIEW, "Review"),
        };
        let bar = Paragraph::new(text)
            .style(Style::new().fg(Color::White))
            .block(Block::default().borders(Borders::ALL).title(title));
        frame.render_widget(bar, area);
    }

    fn render_study_dialog(&self, frame: &mut Frame) {
        let Some(dialog) = self.dialog.as_ref() else {
            return;
        };
        let columns = 1 + dialog.axes.len();
        let max_rows = (0..columns)
            .map(|c| dialog_rows(dialog, c))
            .max()
            .unwrap_or(0);
        let height = ((max_rows + 2) as u16).clamp(5, 24);
        let width = ((columns as u16) * 24).clamp(30, 110);
        let popup = centered_popup(frame.area(), width, height);
        frame.render_widget(Clear, popup);
        let areas = Layout::horizontal(vec![Constraint::Fill(1); columns]).split(popup);
        for (index, area) in areas.iter().enumerate() {
            let focused = index == dialog.column;
            let (title, items): (String, Vec<ListItem>) = if index == 0 {
                let mut rows: Vec<ListItem> = dialog
                    .decks
                    .iter()
                    .zip(&dialog.deck_selected)
                    .map(|(deck, selected)| {
                        ListItem::new(format!(
                            "[{}] {}",
                            if *selected { "x" } else { " " },
                            deck.name
                        ))
                    })
                    .collect();
                rows.push(ListItem::new("New deck…"));
                ("Decks".to_string(), rows)
            } else {
                let axis = &dialog.axes[index - 1];
                let rows = axis
                    .values
                    .iter()
                    .zip(&axis.selected)
                    .map(|(value, selected)| {
                        ListItem::new(format!("[{}] {}", if *selected { "x" } else { " " }, value))
                    })
                    .collect();
                (axis.key.clone(), rows)
            };
            let border_style = if focused {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            let list = List::new(items)
                .highlight_style(Style::new().bg(Color::White).fg(Color::Black))
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .title(title)
                        .border_style(border_style)
                        .title_style(border_style),
                );
            let mut state = ratatui::widgets::ListState::default();
            if focused {
                state.select(Some(dialog.cursor));
            }
            frame.render_stateful_widget(list, *area, &mut state);
        }
    }
}

/// Spawn the producer thread for one Rig run: it builds a
/// current-thread tokio runtime and steps one `RigDriver` for the
/// whole user turn. Text streams as [`AgentEvent::Text`]; at a
/// tool-call batch it sends the batch with a reply oneshot and blocks
/// until the UI answers — `Continue` records the results and abandons
/// the run (no further model call), `Provide` records them and
/// resumes streaming (a later batch pauses again the same way). Ends
/// with `Done`, `Abandoned`, or `Error`, each carrying what the UI
/// needs to adopt state.
fn spawn_rig_turn_thread(
    config: ProviderConfig,
    system: String,
    user_text: String,
    history: Vec<RigMessage>,
    tx: Sender<AgentEvent>,
) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = tx.send(AgentEvent::Error(format!(
                    "Provider error: {}",
                    truncate_error(&anyhow::Error::new(err))
                )));
                return;
            }
        };
        runtime.block_on(async move {
            let mut driver = RigDriver::new(&config, system, history, user_text);
            loop {
                let event = match driver.next_event().await {
                    Ok(event) => event,
                    Err(err) => {
                        let _ = tx.send(AgentEvent::Error(format!(
                            "Provider error: {}",
                            truncate_error(&err)
                        )));
                        return;
                    }
                };
                match event {
                    DriverEvent::Text(text) => {
                        let _ = tx.send(AgentEvent::Text(text));
                    }
                    DriverEvent::ToolCalls(calls) => {
                        let (reply_tx, reply_rx) = oneshot::channel();
                        if tx
                            .send(AgentEvent::ToolCalls {
                                calls,
                                reply: reply_tx,
                            })
                            .is_err()
                        {
                            return;
                        }
                        match reply_rx.await {
                            Ok(BatchDecision::Continue(results)) => {
                                let _ = driver.provide_tool_results(results);
                                let _ = tx.send(AgentEvent::Abandoned {
                                    history: driver.history(),
                                });
                                return;
                            }
                            Ok(BatchDecision::Provide(results)) => {
                                if let Err(err) = driver.provide_tool_results(results) {
                                    let _ = tx.send(AgentEvent::Error(format!(
                                        "Provider error: {}",
                                        truncate_error(&err)
                                    )));
                                    return;
                                }
                            }
                            Err(_) => {
                                let _ = tx.send(AgentEvent::Abandoned {
                                    history: driver.history(),
                                });
                                return;
                            }
                        }
                    }
                    DriverEvent::Done { history, .. } => {
                        let _ = tx.send(AgentEvent::Done { history });
                        return;
                    }
                }
            }
        });
    });
}

/// Execute one approved tool call through SQL, returning the summary line
/// shown on the proposal bubble: a created deck/card id, or an error such
/// as `Deck '{deck_name}' not found` when an add-card names no real deck.
async fn execute_tool_call(db: &DbSession, call: &ToolCall) -> Result<String> {
    match call {
        ToolCall::AddDeck(args) => {
            let _ = db.create_deck(&args.name, Some(&args.description)).await?;
            Ok(format!("Deck '{}' created", args.name))
        }
        ToolCall::AddCard(args) => {
            let decks = db.list_decks().await?;
            let Some(deck) = decks.iter().find(|deck| deck.name == args.deck_name) else {
                return Err(anyhow!("Deck '{}' not found", args.deck_name));
            };
            let card_id = db.create_card(deck.id, &args.front, &args.back).await?;
            for tag in &args.tags {
                db.add_card_tag(card_id, &tag.key, &tag.value)
                    .await
                    .map_err(|err| {
                        anyhow!(
                            "Card added to '{}' but tagging failed ({}={}): {err:#}",
                            args.deck_name,
                            tag.key,
                            tag.value
                        )
                    })?;
            }
            Ok(format!("Card added to '{}'", args.deck_name))
        }
        ToolCall::SetCardTags(args) => {
            let decks = db.list_decks().await?;
            let Some(deck) = decks.iter().find(|deck| deck.name == args.deck_name) else {
                return Err(anyhow!("Deck '{}' not found", args.deck_name));
            };
            let cards = db.list_cards_in_deck(deck.id).await?;
            let Some(card) = cards.iter().find(|card| card.front == args.front) else {
                return Err(anyhow!(
                    "Card '{}' not found in deck '{}'",
                    args.front,
                    args.deck_name
                ));
            };
            let mut keys: Vec<&str> = Vec::new();
            for tag in &args.tags {
                if !keys.contains(&tag.key.as_str()) {
                    keys.push(tag.key.as_str());
                }
            }
            for key in keys {
                let values: Vec<String> = args
                    .tags
                    .iter()
                    .filter(|tag| tag.key == key)
                    .map(|tag| tag.value.clone())
                    .collect();
                db.set_card_tags(card.id, key, &values).await?;
            }
            Ok(format!("Tags updated on '{}'", args.front))
        }
        ToolCall::UpdateDeckDescription(args) => {
            let decks = db.list_decks().await?;
            let Some(deck) = decks.iter().find(|deck| deck.name == args.deck_name) else {
                return Err(anyhow!("Deck '{}' not found", args.deck_name));
            };
            db.update_deck_description(deck.id, &args.description)
                .await?;
            Ok(format!("Description updated on '{}'", args.deck_name))
        }
    }
}

fn centered_popup(area: Rect, width: u16, height: u16) -> Rect {
    let [row] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    let [popup] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(row);
    popup
}

/// Env value when set to a non-blank string; the value is never printed.
fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// Replace the database path in a Postgres URL, keeping credentials and any
/// query string. Only the returned string carries credentials — callers must
/// never print or log it.
///
/// `postgres://user@localhost:5432/postgres?sslmode=disable` with `cards`
/// becomes `postgres://user@localhost:5432/cards?sslmode=disable`; a URL
/// without a path (`postgres://localhost:5432`) gains one.
fn replace_dbname(url: &str, name: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, format!("?{query}")),
        None => (url, String::new()),
    };
    let after_scheme = base.find("://").map_or(0, |idx| idx + 3);
    let replaced = match base[after_scheme..].find('/') {
        Some(idx) => format!("{}{}", &base[..after_scheme + idx + 1], name),
        None => format!("{base}/{name}"),
    };
    format!("{replaced}{query}")
}

/// Admin connection URL for the temp-database lifecycle: the
/// `AATHIFY_ADMIN_DATABASE_URL` value, else `DATABASE_URL` with its database
/// path swapped for `postgres`, else a localhost default. Never printed.
fn derive_admin_url(admin_env: Option<String>, database_env: Option<String>) -> String {
    if let Some(url) = admin_env {
        return url;
    }
    if let Some(url) = database_env {
        return replace_dbname(&url, "postgres");
    }
    String::from("postgres://postgres@localhost:5432/postgres")
}

/// Locate `flyway/migrations` in the working directory or its ancestors
/// (the example runs from the repo root or `rust/`).
fn find_migrations_dir() -> Result<PathBuf> {
    let mut dir = std::env::current_dir().context("locate migrations")?;
    for _ in 0..=4 {
        let candidate = dir.join("flyway").join("migrations");
        if candidate.is_dir() {
            return Ok(candidate);
        }
        let Some(parent) = dir.parent() else {
            break;
        };
        dir = parent.to_path_buf();
    }
    Err(anyhow!("flyway/migrations not found in cwd ancestors"))
}

/// Flyway migration files (`flyway/migrations/*.sql`), sorted by filename so
/// future migrations apply automatically without touching this example.
fn migration_files() -> Result<Vec<PathBuf>> {
    let dir = find_migrations_dir()?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .with_context(|| format!("read {}", dir.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.to_string_lossy().ends_with(".sql"))
        .collect();
    files.sort();
    if files.is_empty() {
        return Err(anyhow!("no *.sql migrations found in {}", dir.display()));
    }
    Ok(files)
}

/// Validate a temp-database name for the lifecycle helpers below:
/// 1..=63 chars from `[a-z0-9_]`, so it can be safely quoted as an identifier.
fn validate_database_name(name: &str) -> Result<()> {
    let is_valid = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if is_valid {
        Ok(())
    } else {
        Err(anyhow!(
            "invalid database name: expected 1..=63 chars from [a-z0-9_]"
        ))
    }
}

/// Open a raw Postgres connection; the URL carries credentials and is
/// never printed.
async fn connect_postgres(url: &str) -> Result<tokio_postgres::Client> {
    let (client, connection) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok(client)
}

/// Create the temp database over an admin connection, returning its URL.
///
/// `name` must satisfy `[a-z0-9_]{1,63}` (validated, then quoted). The
/// returned URL inherits the admin URL's credentials — never print it.
async fn create_temp_database(admin_url: &str, name: &str) -> Result<String> {
    validate_database_name(name)?;
    let client = connect_postgres(admin_url).await?;
    client
        .batch_execute(&format!("CREATE DATABASE \"{name}\""))
        .await?;
    Ok(replace_dbname(admin_url, name))
}

/// Drop the temp database over an admin connection (no error when absent).
///
/// `WITH (FORCE)` terminates sessions still attached to the database, so
/// this is safe to call right after the app's own connection to it closes.
async fn drop_temp_database(admin_url: &str, name: &str) -> Result<()> {
    validate_database_name(name)?;
    let client = connect_postgres(admin_url).await?;
    client
        .batch_execute(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .await?;
    Ok(())
}

/// Apply every sorted `flyway/migrations/*.sql` file verbatim to the temp
/// database over a direct tokio-postgres connection.
async fn apply_migrations(temp_url: &str) -> Result<()> {
    let client = connect_postgres(temp_url).await?;
    for path in migration_files()? {
        let sql =
            std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        client
            .batch_execute(&sql)
            .await
            .with_context(|| format!("apply migration {}", path.display()))?;
    }
    Ok(())
}

/// Create the temp database, apply the Flyway migrations, and seed the demo
/// deck. Returns the session, the seeded deck id, and the temp-database URL
/// (kept by the app for one mid-session reconnect attempt).
async fn setup_session(admin_url: &str, temp_name: &str) -> Result<(DbSession, Uuid, String)> {
    // A crashed run may have left a same-named database behind (pids recycle).
    let _ = drop_temp_database(admin_url, temp_name).await;
    let temp_url = create_temp_database(admin_url, temp_name)
        .await
        .context("create temp database")?;
    // The temp database now exists, so this function owns its cleanup: any
    // later failure drops it (best-effort) before propagating the original
    // error. The caller does not retry the drop, keeping the
    // Postgres-unreachable path to a single clear message.
    match migrate_connect_seed(&temp_url).await {
        Ok((db, deck_id)) => Ok((db, deck_id, temp_url)),
        Err(err) => {
            let _ = drop_temp_database(admin_url, temp_name).await;
            Err(err)
        }
    }
}

/// Migrate the temp database, connect a session, and seed the demo deck.
async fn migrate_connect_seed(temp_url: &str) -> Result<(DbSession, Uuid)> {
    apply_migrations(temp_url).await?;
    let db = DbSession::connect(temp_url)
        .await
        .context("connect temp database")?;
    let deck_id = db.create_deck(DECK_NAME, Some(DECK_DESCRIPTION)).await?;
    for (translit, english, tags) in TAMIL_VOCAB {
        let card_id = db.create_card(deck_id, english, translit).await?;
        for (key, value) in tags {
            db.add_card_tag(card_id, key, value).await?;
        }
    }
    Ok((db, deck_id))
}

/// Best-effort temp-database cleanup; a failure warns on stderr, not fatally.
fn cleanup_temp_database(runtime: &tokio::runtime::Runtime, admin_url: &str, temp_name: &str) {
    if let Err(err) = runtime.block_on(drop_temp_database(admin_url, temp_name)) {
        eprintln!("card_review: could not drop temp database {temp_name}: {err:#}");
    }
}

/// Enter the alternate screen, run the review loop, restore the terminal.
fn run_ui(
    db: DbSession,
    handle: Handle,
    deck_id: Uuid,
    temp_db_url: String,
    active_deck: Option<Deck>,
) -> Result<()> {
    let mut terminal = init_terminal(io::stdout())?;
    let mut app = App::build_app(db, handle, deck_id, temp_db_url, active_deck);
    let run_result = run(&mut terminal, &mut app);
    restore_terminal(&mut terminal);
    run_result
}

fn main() -> Result<()> {
    srs_tui::agent::load_keys_env();
    eprintln!(
        "agent trace log: {}",
        srs_tui::agent::trace_log_path().display()
    );
    let admin_url = derive_admin_url(
        non_empty_env("AATHIFY_ADMIN_DATABASE_URL"),
        non_empty_env("DATABASE_URL"),
    );
    let temp_name = format!("aathify_cards_{}", std::process::id());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (db, deck_id, temp_db_url) = match runtime.block_on(setup_session(&admin_url, &temp_name)) {
        Ok(setup) => setup,
        Err(err) => {
            // setup_session already dropped anything it created, so there is
            // nothing to clean up here; attempting another drop would only add
            // a confusing second error when Postgres is unreachable.
            eprintln!(
                "card_review: could not prepare the temp review database.\n{err:#}\n\
                 Set AATHIFY_ADMIN_DATABASE_URL (or DATABASE_URL) to a reachable Postgres and retry."
            );
            std::process::exit(1);
        }
    };
    let active_deck = Deck {
        id: deck_id,
        name: DECK_NAME.to_string(),
        description: DECK_DESCRIPTION.to_string(),
    };
    let handle = runtime.handle().clone();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_hook(info);
    }));

    let task =
        runtime.spawn_blocking(move || run_ui(db, handle, deck_id, temp_db_url, Some(active_deck)));
    let join = runtime.block_on(task);
    // The temp database is dropped however the UI ended, panics included.
    cleanup_temp_database(&runtime, &admin_url, &temp_name);
    match join {
        Ok(Ok(())) => Ok(()),
        Ok(Err(err)) => Err(err),
        Err(join_err) if join_err.is_panic() => std::panic::resume_unwind(join_err.into_panic()),
        Err(err) => Err(anyhow!("review UI task failed: {err}")),
    }
}

fn init_terminal(stdout: Stdout) -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = stdout;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    Terminal::new(CrosstermBackend::new(stdout)).map_err(anyhow::Error::from)
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>, app: &mut App) -> Result<()> {
    loop {
        if event::poll(Duration::from_millis(100))? {
            match event::read()? {
                Event::Key(key) => {
                    if app.handle_key(key) {
                        break;
                    }
                }
                Event::Mouse(mouse) => match mouse.kind {
                    event::MouseEventKind::ScrollUp => app.history.scroll_up(1),
                    event::MouseEventKind::ScrollDown => app.history.scroll_down(1),
                    _ => {}
                },
                _ => {}
            }
        }
        app.tick_agent();
        terminal.draw(|frame| app.render(frame))?;
    }
    Ok(())
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) {
    let _ = disable_raw_mode();
    let _ = execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    );
    let _ = terminal.show_cursor();
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    /// Status snapshot for the chip tests: the given buckets and next
    /// due time.
    fn make_status(
        immediate: i64,
        within_6h: i64,
        recent: i64,
        next_due_at: Option<DateTime<Utc>>,
    ) -> DeckReviewStatus {
        DeckReviewStatus {
            immediate_count: immediate,
            due_within_window_count: within_6h,
            recently_reviewed_count: recent,
            next_due_at,
        }
    }

    #[test]
    fn build_system_prompt_includes_active_deck_and_card_context() {
        let deck = Deck {
            id: Uuid::nil(),
            name: "tamil-vocab".to_string(),
            description: DECK_DESCRIPTION.to_string(),
        };
        let with_deck = build_system_prompt(Some(&deck), None, false);
        assert!(with_deck.contains("tamil-vocab"));
        assert!(with_deck.contains("Madurai"), "{with_deck}");
        assert!(with_deck.contains("kotuntamil"), "{with_deck}");
        assert!(with_deck.contains("add_card"));
        assert!(with_deck.contains("deck_name=\"tamil-vocab\""));
        assert!(
            with_deck.contains("spoken forms over literary"),
            "{with_deck}"
        );
        assert!(with_deck.contains("Do not flatter"), "{with_deck}");
        assert!(
            with_deck.contains("permission before proposing a deck change"),
            "{with_deck}"
        );
        assert!(with_deck.contains("does not execute it"), "{with_deck}");
        // The deck list lives in the queued session context, not here.
        assert!(!with_deck.contains("Known decks:"), "{with_deck}");
        assert!(!with_deck.contains("recommend another card"));
        assert!(!with_deck.contains(&deck.id.to_string()), "{with_deck}");
        assert!(!with_deck.contains("current card"));
        assert!(with_deck.contains("Latin characters only"), "{with_deck}");

        let card = Card {
            id: "1".to_string(),
            front: Text::from("father"),
            back: Text::from("tandai"),
        };
        let with_card = build_system_prompt(Some(&deck), Some(&card), false);
        assert!(with_card.contains("front \"father\""), "{with_card}");
        assert!(with_card.contains("back \"tandai\""), "{with_card}");

        let bare = build_system_prompt(None, None, false);
        assert!(bare.contains("Latin characters only"), "{bare}");
        assert!(!bare.contains("currently studying"));
        assert!(!bare.contains("active deck"));
        assert!(!bare.contains("current card"));

        // Suggest follow-ups get the strong directive: prefer one card,
        // occasionally a small batch of 2-3, as tool calls.
        let recommend = build_system_prompt(Some(&deck), None, true);
        assert!(
            recommend.contains("clicked \"suggest another card\""),
            "{recommend}"
        );
        assert!(
            recommend.contains("does not execute anything"),
            "{recommend}"
        );
        assert!(
            recommend.contains("Prefer a single add_card proposal"),
            "{recommend}"
        );
        assert!(
            recommend.contains("occasionally propose 2-3"),
            "{recommend}"
        );
        assert!(!recommend.contains("exactly one"), "{recommend}");
        assert!(recommend.contains("sequential approval"), "{recommend}");
        assert!(recommend.contains("Do not flatter"), "{recommend}");
    }

    #[test]
    fn session_context_lists_decks_and_active_cards_without_ids() {
        let card_id = Uuid::new_v4();
        let decks = vec![
            Deck {
                id: Uuid::nil(),
                name: "tamil-vocab".to_string(),
                description: DECK_DESCRIPTION.to_string(),
            },
            Deck {
                id: Uuid::nil(),
                name: "spanish-basics".to_string(),
                description: "Spanish words".to_string(),
            },
        ];
        let cards = vec![
            DeckCard {
                id: card_id,
                front: "father".to_string(),
                back: "appā".to_string(),
            },
            DeckCard {
                id: Uuid::nil(),
                front: "hello".to_string(),
                back: "vaṇakkam".to_string(),
            },
        ];
        let context = build_session_context(&decks, &decks[0], &cards);
        assert!(context.contains("Session context:"), "{context}");
        assert!(context.contains("- tamil-vocab: "), "{context}");
        assert!(context.contains("Madurai"), "{context}");
        assert!(context.contains("kotuntamil"), "{context}");
        assert!(
            context.contains("- spanish-basics: Spanish words"),
            "{context}"
        );
        assert!(context.contains("Active deck: tamil-vocab"), "{context}");
        assert!(
            context.contains("- front \"father\" / back \"appā\""),
            "{context}"
        );
        assert!(
            context.contains("- front \"hello\" / back \"vaṇakkam\""),
            "{context}"
        );
        assert!(!context.contains(&card_id.to_string()), "{context}");

        let empty = build_session_context(&decks, &decks[0], &[]);
        assert!(empty.contains("- (no cards yet)"), "{empty}");
    }

    #[test]
    fn modify_form_fields_roundtrip_and_reject_empty() {
        let deck_call = ToolCall::AddDeck(AddDeckArgs {
            name: "Fruits".to_string(),
            description: "Fruit vocabulary".to_string(),
        });
        let fields = form_fields_for_call(&deck_call);
        assert_eq!(
            fields,
            vec![
                ("Name".to_string(), "Fruits".to_string()),
                ("Description".to_string(), "Fruit vocabulary".to_string()),
            ]
        );
        let values: Vec<String> = fields.into_iter().map(|(_, value)| value).collect();
        assert_eq!(
            tool_call_from_fields(&deck_call, &values),
            Ok(deck_call.clone())
        );

        let card_call = ToolCall::AddCard(AddCardArgs {
            deck_name: "tamil-vocab".to_string(),
            front: "father".to_string(),
            back: "appā".to_string(),
            tags: vec![TagValue {
                key: "part_of_speech".to_string(),
                value: "noun".to_string(),
            }],
        });
        let fields = form_fields_for_call(&card_call);
        assert_eq!(fields[0].0, "Deck");
        assert_eq!(fields[1].0, "Front");
        assert_eq!(fields[2].0, "Back");
        assert_eq!(fields[3].0, "Tags");
        assert_eq!(fields[3].1, "part_of_speech=noun");
        let values: Vec<String> = fields.into_iter().map(|(_, value)| value).collect();
        assert_eq!(
            tool_call_from_fields(&card_call, &values),
            Ok(card_call.clone())
        );

        assert!(tool_call_from_fields(
            &card_call,
            &[
                "tamil-vocab".into(),
                "  ".into(),
                "appā".into(),
                String::new()
            ]
        )
        .is_err());
        // Empty Tags field is allowed and yields no tags.
        match tool_call_from_fields(
            &card_call,
            &[
                "tamil-vocab".into(),
                "father".into(),
                "appā".into(),
                String::new(),
            ],
        ) {
            Ok(ToolCall::AddCard(args)) => assert!(args.tags.is_empty()),
            other => panic!("expected add_card, got {other:?}"),
        }
        assert!(parse_tag_values("noun").is_err());
        assert!(parse_tag_values("usage=").is_err());
        assert_eq!(
            parse_tag_values("usage=informal, part_of_speech = noun")
                .expect("tags parse")
                .len(),
            2
        );

        // UpdateDeckDescription: Deck + Description, empty description ok.
        let update_call = ToolCall::UpdateDeckDescription(UpdateDeckDescriptionArgs {
            deck_name: "tamil-vocab".to_string(),
            description: String::new(),
        });
        let fields = form_fields_for_call(&update_call);
        assert_eq!(fields[0].0, "Deck");
        assert_eq!(fields[1].0, "Description");
        assert_eq!(
            tool_call_from_fields(
                &update_call,
                &fields.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()
            ),
            Ok(update_call.clone())
        );
        assert!(tool_call_from_fields(&update_call, &["  ".into(), "anything".into()]).is_err());
        assert!(tool_call_from_fields(&deck_call, &["Fruits".into()]).is_err());
    }

    #[test]
    fn build_tag_filter_groups_selected_and_omits_empty() {
        let axes = vec![
            TagAxisState {
                key: "part_of_speech".to_string(),
                values: vec!["noun".to_string(), "verb".to_string()],
                selected: vec![true, false],
            },
            TagAxisState {
                key: "usage".to_string(),
                values: vec!["informal".to_string(), "formal".to_string()],
                selected: vec![false, false],
            },
        ];
        assert_eq!(
            build_tag_filter(&axes),
            json!({ "part_of_speech": ["noun"] })
        );
        assert_eq!(build_tag_filter(&[]), json!({}));
        assert_eq!(tag_filter_summary(&axes), "part_of_speech=noun");

        let decks = vec![
            Deck {
                id: Uuid::nil(),
                name: "a".to_string(),
                description: String::new(),
            },
            Deck {
                id: Uuid::new_v4(),
                name: "b".to_string(),
                description: String::new(),
            },
        ];
        assert_eq!(selected_deck_ids(&decks, &[false, true]), vec![decks[1].id]);
        assert!(selected_deck_ids(&decks, &[false, false]).is_empty());
    }

    #[test]
    fn validate_new_deck_name_rejects_empty_and_duplicate() {
        let existing = vec![Deck {
            id: Uuid::nil(),
            name: "tamil-vocab".to_string(),
            description: String::new(),
        }];
        assert!(validate_new_deck_name("  ", &existing).is_err());
        assert_eq!(
            validate_new_deck_name("tamil-vocab", &existing),
            Err("Deck named 'tamil-vocab' already exists.".to_string())
        );
        assert!(validate_new_deck_name("spanish-basics", &existing).is_ok());
        assert!(validate_new_deck_name(" tamil-vocab ", &existing).is_err());
    }

    #[test]
    fn cycle_deck_index_wraps_both_directions() {
        assert_eq!(cycle_deck_index(0, -1, 3), 2);
        assert_eq!(cycle_deck_index(2, 1, 3), 0);
        assert_eq!(cycle_deck_index(1, 1, 3), 2);
        assert_eq!(cycle_deck_index(1, -1, 3), 0);
        assert_eq!(cycle_deck_index(0, 1, 1), 0);
        assert_eq!(cycle_deck_index(0, -1, 1), 0);
        assert_eq!(cycle_deck_index(0, 1, 0), 0);
    }

    #[test]
    fn modify_fields_deck_is_select_over_existing_decks() {
        let card_call = ToolCall::AddCard(AddCardArgs {
            deck_name: "b-deck".to_string(),
            front: "father".to_string(),
            back: "appā".to_string(),
            tags: Vec::new(),
        });
        let decks = vec!["a-deck".to_string(), "b-deck".to_string()];
        let fields = modify_fields_for_call(&card_call, &decks);
        assert_eq!(fields.len(), 4);
        assert_eq!(fields[0].label, "Deck");
        assert_eq!(deck_field_value(&fields[0]), "b-deck");
        match &fields[0].kind {
            ModifyFieldKind::Select { options, index } => {
                assert_eq!(options, &decks);
                assert_eq!(*index, 1);
            }
            ModifyFieldKind::Text(_) => panic!("deck field must be a select"),
        }
        // Values feed the unchanged values-based rebuild.
        assert_eq!(
            tool_call_from_fields(&card_call, &field_values(&fields)),
            Ok(card_call.clone())
        );

        // A proposed deck missing from the list is prepended and
        // preselected, preserving its value.
        let ghost = ToolCall::AddCard(AddCardArgs {
            deck_name: "ghost".to_string(),
            ..AddCardArgs {
                deck_name: "b-deck".to_string(),
                front: "father".to_string(),
                back: "appā".to_string(),
                tags: Vec::new(),
            }
        });
        let fields = modify_fields_for_call(&ghost, &decks);
        assert_eq!(deck_field_value(&fields[0]), "ghost");
        match &fields[0].kind {
            ModifyFieldKind::Select { options, index } => {
                assert_eq!(
                    options,
                    &vec![
                        "ghost".to_string(),
                        "a-deck".to_string(),
                        "b-deck".to_string()
                    ]
                );
                assert_eq!(*index, 0);
            }
            ModifyFieldKind::Text(_) => panic!("deck field must be a select"),
        }
        assert_eq!(
            tool_call_from_fields(&ghost, &field_values(&fields)),
            Ok(ghost.clone())
        );

        // AddDeck stays all-text.
        let deck_call = ToolCall::AddDeck(AddDeckArgs {
            name: "Fruits".to_string(),
            description: "Fruit vocabulary".to_string(),
        });
        let fields = modify_fields_for_call(&deck_call, &decks);
        assert!(fields
            .iter()
            .all(|field| matches!(field.kind, ModifyFieldKind::Text(_))));
        assert_eq!(
            tool_call_from_fields(&deck_call, &field_values(&fields)),
            Ok(deck_call.clone())
        );
    }

    /// The status line shows one chip per bucket on that bucket's color —
    /// the same red/yellow/green as the card's next-review thresholds —
    /// with black bold text and two spaces of padding inside each chip:
    /// three bg-colored segments directly adjacent, with no separator
    /// span between them, as one contiguous bar.
    #[test]
    fn status_line_colors_each_bucket_chip() {
        let now = Utc::now();
        let line = status_line(&make_status(2, 5, 7, None), now, None);
        let chips: Vec<&Span<'static>> = line.spans.iter().collect();
        assert_eq!(chips.len(), 3, "three chips with no separator spans");
        assert_eq!(chips[0].content.to_string(), "  Due now: 2  ");
        assert_eq!(chips[0].style.bg, Some(SOON_COLOR));
        assert_eq!(chips[1].content.to_string(), "  Due ≤6h: 5  ");
        assert_eq!(chips[1].style.bg, Some(TODAY_COLOR));
        assert_eq!(chips[2].content.to_string(), "  Reviewed <6h ago: 7  ");
        assert_eq!(chips[2].style.bg, Some(LATER_COLOR));
        for chip in &chips {
            assert_eq!(chip.style.fg, Some(Color::Black));
            assert!(chip.style.add_modifier.contains(Modifier::BOLD));
            // Two spaces of padding live inside the chip's own colored span.
            let text = chip.content.to_string();
            assert!(
                text.starts_with("  ")
                    && !text.starts_with("   ")
                    && text.ends_with("  ")
                    && !text.ends_with("   "),
                "chip text must carry two leading and trailing spaces: {text:?}"
            );
        }
        // No separator span between chips: the joined text is exactly the
        // padded segment texts back to back (four spaces where a chip's
        // trailing pair meets the next chip's leading pair).
        assert_eq!(
            line.spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<String>(),
            "  Due now: 2    Due ≤6h: 5    Reviewed <6h ago: 7  "
        );
        // Colors follow the bucket identity, not the count: zeroed chips
        // keep their colors.
        let zeroed = status_line(&make_status(0, 0, 0, None), now, None);
        assert_eq!(zeroed.spans[0].style.bg, Some(SOON_COLOR));
    }

    /// A completed deck (nothing due now) with a scheduled next card shows
    /// a fourth chip: "Next card due in {interval}", worded and colored by
    /// the shared card.rs thresholds — whole days read green, the 6h
    /// window yellow, minutes under an hour red. While cards are due now,
    /// or with nothing scheduled ahead, the bar stays at three chips.
    #[test]
    fn status_line_appends_next_due_chip_only_when_nothing_is_due() {
        let now = Utc::now();

        // Three days out: green, worded in whole days.
        let line = status_line(
            &make_status(0, 0, 12, Some(now + Duration::days(3))),
            now,
            None,
        );
        assert_eq!(line.spans.len(), 4);
        assert_eq!(line.spans[3].content.to_string(), "  Next card due in 3d  ");
        assert_eq!(line.spans[3].style.bg, Some(Color::LightGreen));
        assert_eq!(line.spans[3].style.fg, Some(Color::Black));
        assert!(line.spans[3].style.add_modifier.contains(Modifier::BOLD));
        for span in &line.spans {
            let text = span.content.to_string();
            assert!(
                text.starts_with("  ")
                    && !text.starts_with("   ")
                    && text.ends_with("  ")
                    && !text.ends_with("   "),
                "every chip, next-due included, carries two-space padding \
                 inside its span: {text:?}"
            );
        }
        // Four chips back to back, no separator spans between them.
        assert_eq!(
            line.spans
                .iter()
                .map(|span| span.content.to_string())
                .collect::<String>(),
            "  Due now: 0    Due ≤6h: 0    Reviewed <6h ago: 12    \
             Next card due in 3d  "
        );

        // Three hours out: yellow, worded in hours.
        let line = status_line(
            &make_status(0, 0, 0, Some(now + Duration::hours(3))),
            now,
            None,
        );
        assert_eq!(line.spans.len(), 4);
        assert_eq!(line.spans[3].content.to_string(), "  Next card due in 3h  ");
        assert_eq!(line.spans[3].style.bg, Some(Color::LightYellow));

        // Half an hour out: red, worded in minutes.
        let line = status_line(
            &make_status(0, 0, 0, Some(now + Duration::minutes(30))),
            now,
            None,
        );
        assert_eq!(line.spans.len(), 4);
        assert_eq!(
            line.spans[3].content.to_string(),
            "  Next card due in 30m  "
        );
        assert_eq!(line.spans[3].style.bg, Some(Color::Gray));

        // Cards due now: the fourth chip stays hidden even with a
        // scheduled next card.
        let line = status_line(
            &make_status(1, 0, 0, Some(now + Duration::days(3))),
            now,
            None,
        );
        assert_eq!(line.spans.len(), 3);

        // Completed deck with nothing scheduled ahead: three chips.
        let line = status_line(&make_status(0, 0, 0, None), now, None);
        assert_eq!(line.spans.len(), 3);
    }

    #[test]
    fn status_line_appends_forecast_outlook_with_ceiled_max_and_avg() {
        let now = Utc::now();
        let forecast = vec![
            DayForecast {
                day_offset: 0,
                expected_cards: 10.5,
            },
            DayForecast {
                day_offset: 1,
                expected_cards: 0.0,
            },
            DayForecast {
                day_offset: 2,
                expected_cards: 3.0,
            },
        ];
        assert_eq!(workload_summary(&forecast), (10.5, 4.5));

        let line = status_line(&make_status(1, 0, 0, None), now, Some(&forecast));
        let text = line
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect::<String>();
        assert!(text.contains("3d outlook: max 11/day"), "{text}");
        assert!(text.contains("avg 5/day"), "{text}");

        let no_forecast = status_line(&make_status(1, 0, 0, None), now, None);
        let no_text = no_forecast
            .spans
            .iter()
            .map(|span| span.content.to_string())
            .collect::<String>();
        assert!(!no_text.contains("outlook"), "{no_text}");
    }

    /// Fake URLs only: the admin env value wins; otherwise `DATABASE_URL`
    /// gets only its path swapped for `postgres`; otherwise the localhost
    /// default. The swap keeps credentials and query strings.
    #[test]
    fn derive_admin_url_prefers_admin_env_then_swapped_path() {
        assert_eq!(
            replace_dbname("postgres://user:pw@localhost:5432/postgres", "cards_1"),
            "postgres://user:pw@localhost:5432/cards_1"
        );
        assert_eq!(
            replace_dbname("postgres://localhost:5432", "cards"),
            "postgres://localhost:5432/cards"
        );
        assert_eq!(
            derive_admin_url(Some(String::from("postgres://admin@db:5432/maint")), None),
            "postgres://admin@db:5432/maint"
        );
        assert_eq!(
            derive_admin_url(
                None,
                Some(String::from("postgres://u@h:5432/app?sslmode=disable"))
            ),
            "postgres://u@h:5432/postgres?sslmode=disable"
        );
        assert_eq!(
            derive_admin_url(None, None),
            "postgres://postgres@localhost:5432/postgres"
        );
    }
}
