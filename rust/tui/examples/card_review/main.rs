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
use serde_json::json;
use srs_db::{DbSession, Deck, DeckReviewStatus, DueCard, ReviewInput};
use srs_tui::agent::{
    AddCardArgs, AddDeckArgs, PostActionChoice, ProposalChoice, ProposalOutcome, ProviderConfig,
    ToolCall, TurnOutcome,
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
use tokio_postgres::NoTls;
use uuid::Uuid;

const GREETING: &str =
    "Hello! I can quiz you, answer questions about your cards, or draft new ones.";

const GUIDE_REVIEW: &str = "1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_WAITING: &str = "SPACE next · 1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_APPROVING: &str = "←/→ choose · Enter select · Y YES · N NO · M MODIFY";
const GUIDE_POST_APPROVAL: &str = "←/→ choose · Enter select · C continue · S suggest another";

/// Build the system prompt for one agent turn. The base text tells the
/// model it may propose deck actions with its tools, with every action
/// awaiting the user's approval; an active deck pins word/language
/// questions and new flashcards to that existing deck, and a current
/// card (CardHelp) adds its front/back as context.
fn build_system_prompt(active_deck: Option<&Deck>, card: Option<&Card>) -> String {
    let mut prompt = "You are Aathify's study assistant. You may suggest \
        deck actions with the available tools; the user approves every \
        action before it runs."
        .to_string();
    if let Some(deck) = active_deck {
        prompt.push_str(&format!(
            " The user is currently studying the deck \"{}\" — {}. Treat \
             this as the active deck: questions about words or language \
             relate to this deck's subject, and when the user asks to \
             create a flashcard, propose add_card with deck_name=\"{}\" \
             into this existing deck instead of asking which language or \
             deck, or proposing a new deck, unless the user explicitly \
             asks for a new deck.",
            deck.name, deck.description, deck.name
        ));
    }
    if let Some(card) = card {
        prompt.push_str(&format!(
            " The user is asking about the current card: front \"{}\", \
             back \"{}\".",
            card.front.to_string(),
            card.back.to_string()
        ));
    }
    prompt.push_str(
        " Respond using Latin characters only (this TUI renders native \
         scripts poorly): never output Tamil, CJK, emoji, or other \
         non-Latin script — use transliteration instead (e.g. appa, \
         tantai). This applies to tool-call arguments too.",
    );
    prompt
}

const HELP_TEXT: &str = "Help: 1-4 grade the card · Space shows the next card · \
    / picks a deck · Esc asks a question · Ctrl-C quits. Type below and press Enter.";

const ASK_TEXT: &str = "Ask about your Tamil cards below. Press '/' to pick a deck.";

const DECK_NAME: &str = "tamil-vocab";
const DECK_DESCRIPTION: &str = "Tamil vocabulary — transliterations to recall for English glosses.";

/// Seed pairs (transliteration, english gloss) for the demo deck. Fronts are
/// single-line ASCII English glosses to recall, backs are ASCII
/// transliterations; Tamil script is dropped to avoid terminal shaping issues.
const TAMIL_VOCAB: [(&str, &str); 12] = [
    ("vannakkam", "hello"),
    ("nanri", "thank you"),
    ("tanniir", "water"),
    ("viidu", "house"),
    ("puttakam", "book"),
    ("nanpan", "friend"),
    ("caappaadu", "food / meal"),
    ("palli", "school"),
    ("maram", "tree"),
    ("puunai", "cat"),
    ("naay", "dog"),
    ("cantoosam", "happiness"),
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
}

/// One delta (or the end) of an agent turn, arriving from the producer
/// thread that runs it.
enum AgentEvent {
    Text(String),
    Done(TurnOutcome),
    Error(String),
}

/// The system/user pair of a turn, kept so its follow-up round (after a
/// proposal resolves) replays the same conversation opening.
#[derive(Debug, Clone)]
struct AgentCtx {
    system: String,
    user: String,
    /// The original turn's pre-tool-call reply text, carried into a
    /// follow-up turn's assistant message so the model does not repeat
    /// itself. Empty for a plain turn.
    assistant_text: String,
}

/// A turn currently streaming into its bubble.
struct AgentStream {
    id: MessageId,
    rx: Receiver<AgentEvent>,
    ctx: AgentCtx,
}

/// A proposal awaiting the user's decision, with everything its follow-up
/// round needs once it resolves.
struct AwaitingProposal {
    proposal_id: MessageId,
    tool_call_id: String,
    call: ToolCall,
    system: String,
    user: String,
    /// Tool result summary of the approved execution, kept while the
    /// post-action prompt decides whether a follow-up turn reports it.
    /// Empty until the call runs successfully.
    tool_result: String,
    /// The original turn's pre-tool-call reply text, for the follow-up
    /// turn's assistant message if Suggest is chosen.
    assistant_text: String,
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
    deck_selected: usize,
    dialog_open: bool,
    /// Deck review-status counts for the status line, refreshed after every
    /// card push, grade, and deck change. `None` until the first successful
    /// refresh; a database that goes down keeps the last counts on screen.
    status: Option<DeckReviewStatus>,
    /// Code-level review timing config (no settings UI), passed to SQL
    /// on every `plan_review`/`deck_review_status` call.
    timing: ReviewTiming,
    /// The agent turn currently streaming into its bubble, if any.
    agent_stream: Option<AgentStream>,
    /// Ask/CardHelp submits typed while a turn streams or a proposal
    /// awaits: `(system, user)` pairs whose user bubble only pushes when
    /// their turn actually starts.
    pending_submits: VecDeque<AgentCtx>,
    /// The tool proposal currently awaiting YES/NO/MODIFY, if any.
    awaiting: Option<AwaitingProposal>,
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
fn status_line(status: &DeckReviewStatus, now: DateTime<Utc>) -> Line<'static> {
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
            deck_selected: 0,
            dialog_open: false,
            status: None,
            timing: ReviewTiming::default(),
            agent_stream: None,
            pending_submits: VecDeque::new(),
            awaiting: None,
        };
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
        let deck_id = self.deck_id;
        let card = match self
            .db_with_retry(|db| Box::pin(async move { db.next_due_card(deck_id).await }))
        {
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
        let deck_id = self.deck_id;
        let profile = self.timing.profile.clone();
        match self.db_with_retry(|db| {
            let profile = profile.clone();
            Box::pin(async move { db.deck_review_status(deck_id, &profile).await })
        }) {
            DbOutcome::Success(status) => self.status = Some(status),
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

    /// Open the deck picker with the deck list loaded from the database.
    fn open_deck_dialog(&mut self) {
        if self.db_down {
            // Database already latched down: skip the query rather than
            // posting another error bubble.
            return;
        }
        match self.handle.block_on(self.db.list_decks()) {
            Ok(decks) => {
                self.deck_selected = decks
                    .iter()
                    .position(|deck| deck.id == self.deck_id)
                    .unwrap_or(0);
                self.decks = decks;
                self.dialog_open = true;
            }
            Err(err) => {
                self.history
                    .push_info_message(format!("Could not list decks: {err:#}"));
            }
        }
    }

    /// Enter the picked deck: adopt its id, then show its next card — or,
    /// for a completed deck, land in Waiting with no current card, where
    /// Space retries and grades/help no-op.
    fn pick_deck(&mut self) {
        self.dialog_open = false;
        let Some(deck) = self.decks.get(self.deck_selected) else {
            return;
        };
        self.deck_id = deck.id;
        self.active_deck = Some(deck.clone());
        if !self.push_next_card() {
            self.mode = Mode::Waiting;
        }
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
        let system = if self.mode == Mode::CardHelp {
            let card = self.current.as_ref().map(card_from_due);
            build_system_prompt(self.active_deck.as_ref(), card.as_ref())
        } else {
            build_system_prompt(self.active_deck.as_ref(), None)
        };
        let ctx = AgentCtx {
            system,
            user: question.clone(),
            assistant_text: String::new(),
        };
        // While a turn streams or a proposal awaits, the input stays
        // visible but submits queue: the input clears now, the user bubble
        // pushes only when the queued turn actually starts.
        if self.agent_busy() {
            self.pending_submits.push_back(ctx);
            return;
        }
        if self.mode == Mode::CardHelp {
            self.ask_question_about_current_card(Text::from(question));
        } else {
            self.history.submit_user_message(lines);
        }
        if !self.begin_agent_turn(ctx.system, ctx.user) {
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

    /// Start one agent turn for `(system, user)`: pushes the streaming
    /// bubble and spawns the producer thread. When the provider is not
    /// configured, posts an info bubble instead and returns false.
    fn begin_agent_turn(&mut self, system: String, user: String) -> bool {
        let config = match ProviderConfig::from_env() {
            Ok(config) => config,
            Err(message) => {
                self.history.push_info_message(message);
                return false;
            }
        };
        let ctx = AgentCtx {
            system,
            user,
            assistant_text: String::new(),
        };
        self.start_agent_stream(config, ctx, None)
    }

    /// Start the follow-up turn answering a resolved proposal with its
    /// tool `result` (same context the original turn ran with). The input
    /// is visible again (`Ask`) while it streams; submits queue.
    fn begin_followup_turn(
        &mut self,
        system: String,
        user: String,
        assistant_text: String,
        tool_call_id: String,
        call: ToolCall,
        result: String,
    ) {
        self.mode = Mode::Ask;
        let config = match ProviderConfig::from_env() {
            Ok(config) => config,
            Err(message) => {
                self.history.push_info_message(message);
                self.start_next_pending();
                return;
            }
        };
        let ctx = AgentCtx {
            system,
            user,
            assistant_text,
        };
        self.start_agent_stream(config, ctx, Some((tool_call_id, call, result)));
    }

    /// Push the streaming bubble and spawn the producer thread running one
    /// turn (a plain turn, or `followup` = tool id/call/result answering an
    /// earlier call) into it.
    fn start_agent_stream(
        &mut self,
        config: ProviderConfig,
        ctx: AgentCtx,
        followup: Option<(String, ToolCall, String)>,
    ) -> bool {
        let (tx, rx) = mpsc::channel();
        spawn_agent_turn(config, ctx.clone(), followup, tx);
        let id = self.history.push_streaming_message();
        self.agent_stream = Some(AgentStream { id, rx, ctx });
        true
    }

    /// Drain the streaming turn's channel into its bubble: text appends;
    /// an error fails the bubble and frees the queue; done finishes it and
    /// either opens the approval dialogue for its tool call (mode
    /// `Approving`, selection defaulting to YES) or, for a plain answer,
    /// returns to `Ask` and starts the next queued submit.
    fn tick_agent(&mut self) {
        let Some(stream) = self.agent_stream.take() else {
            return;
        };
        let AgentStream { id, rx, ctx } = stream;
        let mut outcome: Option<TurnOutcome> = None;
        let mut failure: Option<String> = None;
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(AgentEvent::Text(chunk)) => {
                    self.history.append_to_streaming(id, &chunk);
                }
                Ok(AgentEvent::Done(done)) => {
                    outcome = Some(done);
                    break;
                }
                Ok(AgentEvent::Error(message)) => {
                    failure = Some(message);
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if let Some(message) = failure {
            self.history.fail_streaming(id, message);
            self.awaiting = None;
            self.mode = Mode::Ask;
            self.start_next_pending();
            return;
        }
        let Some(outcome) = outcome else {
            if disconnected {
                self.history.finish_streaming(id);
                self.mode = Mode::Ask;
                self.start_next_pending();
            } else {
                self.agent_stream = Some(AgentStream { id, rx, ctx });
            }
            return;
        };
        self.history.finish_streaming(id);
        let TurnOutcome {
            text: assistant_text,
            tool_call,
            tool_call_id,
        } = outcome;
        match tool_call {
            Some(call) => {
                let proposal_id = self.history.push_tool_proposal(call.clone());
                self.awaiting = Some(AwaitingProposal {
                    proposal_id,
                    tool_call_id: tool_call_id.unwrap_or_default(),
                    call,
                    system: ctx.system,
                    user: ctx.user,
                    tool_result: String::new(),
                    assistant_text,
                });
                self.mode = Mode::Approving;
            }
            None => {
                self.mode = Mode::Ask;
                self.start_next_pending();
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
        while let Some(ctx) = self.pending_submits.pop_front() {
            self.history
                .submit_user_message(vec![Line::from(ctx.user.clone())]);
            if self.begin_agent_turn(ctx.system, ctx.user) {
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
    fn run_approved_call(&mut self, awaiting: AwaitingProposal, call: ToolCall, modified: bool) {
        let AwaitingProposal {
            proposal_id,
            tool_call_id,
            system,
            user,
            assistant_text,
            ..
        } = awaiting;
        match self.execute_proposal(&call) {
            Ok(summary) => {
                let outcome = if modified {
                    ProposalOutcome::Modified {
                        summary: summary.clone(),
                    }
                } else {
                    ProposalOutcome::Approved {
                        summary: summary.clone(),
                    }
                };
                self.history.resolve_tool_proposal(proposal_id, outcome);
                let suggest_label = match &call {
                    ToolCall::AddCard(_) => "SUGGEST ANOTHER CARD",
                    ToolCall::AddDeck(_) => "SUGGEST ANOTHER ACTION",
                };
                self.history
                    .push_continue_prompt(summary.clone(), suggest_label);
                self.awaiting = Some(AwaitingProposal {
                    proposal_id,
                    tool_call_id,
                    call,
                    system,
                    user,
                    tool_result: summary,
                    assistant_text,
                });
                self.mode = Mode::PostApproval;
            }
            Err(err) => {
                let summary = truncate_error(&err);
                self.history
                    .resolve_tool_proposal(proposal_id, ProposalOutcome::Failed { summary });
                self.mode = Mode::Ask;
                self.start_next_pending();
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
                let (proposal_id, prefill) = (
                    awaiting.proposal_id,
                    match &awaiting.call {
                        ToolCall::AddDeck(args) => {
                            format!("{} | {}", args.name, args.description)
                        }
                        ToolCall::AddCard(args) => {
                            format!("{} | {} | {}", args.deck_name, args.front, args.back)
                        }
                    },
                );
                self.history
                    .set_proposal_selection(proposal_id, ProposalChoice::Modify);
                self.input.set_text(&prefill);
                self.mode = Mode::EditingProposal;
            }
            ProposalChoice::Yes => {
                let Some(awaiting) = self.awaiting.take() else {
                    return;
                };
                let call = awaiting.call.clone();
                self.run_approved_call(awaiting, call, false);
            }
            ProposalChoice::No => {
                let Some(awaiting) = self.awaiting.take() else {
                    return;
                };
                self.history
                    .resolve_tool_proposal(awaiting.proposal_id, ProposalOutcome::Rejected);
                self.mode = Mode::Ask;
                self.start_next_pending();
            }
        }
    }

    /// Submit the edited proposal arguments: parse the `|`-separated input
    /// back into a call of the proposed kind and run it as an approval. An
    /// unparseable edit posts an info bubble, restores the typed text, and
    /// stays in `EditingProposal`.
    fn submit_modified_proposal(&mut self) {
        let lines = self.input.take();
        let text = lines
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let (parsed, expected) = match self.awaiting.as_ref() {
            Some(awaiting) => {
                let parts: Vec<&str> = text.split('|').map(|part| part.trim()).collect();
                let all_filled = parts.iter().all(|part| !part.is_empty());
                match &awaiting.call {
                    ToolCall::AddDeck(_) => (
                        (parts.len() == 2 && all_filled).then(|| {
                            ToolCall::AddDeck(AddDeckArgs {
                                name: parts[0].to_string(),
                                description: parts[1].to_string(),
                            })
                        }),
                        "`name | description`",
                    ),
                    ToolCall::AddCard(_) => (
                        (parts.len() == 3 && all_filled).then(|| {
                            ToolCall::AddCard(AddCardArgs {
                                deck_name: parts[0].to_string(),
                                front: parts[1].to_string(),
                                back: parts[2].to_string(),
                            })
                        }),
                        "`deck_name | front | back`",
                    ),
                }
            }
            None => return,
        };
        let Some(call) = parsed else {
            self.history.push_info_message(format!(
                "Could not parse modified action: expected {expected}"
            ));
            self.input.set_text(&text);
            return;
        };
        let Some(awaiting) = self.awaiting.take() else {
            return;
        };
        self.run_approved_call(awaiting, call, true);
    }

    /// Handle a key event. Returns true when the app should quit.
    fn handle_key(&mut self, key: event::KeyEvent) -> bool {
        if (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('d'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return true;
        }
        if self.dialog_open {
            match key.code {
                KeyCode::Enter => self.pick_deck(),
                KeyCode::Up => self.deck_selected = self.deck_selected.saturating_sub(1),
                KeyCode::Down => {
                    self.deck_selected =
                        (self.deck_selected + 1).min(self.decks.len().saturating_sub(1));
                }
                KeyCode::Esc => {
                    self.dialog_open = false;
                    self.enter_ask();
                }
                _ => {}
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
            KeyCode::Char('/') => self.open_deck_dialog(),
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

    /// Act on the post-action prompt's `choice`: Continue silently
    /// resumes review (next card, or Waiting for a completed deck) with
    /// no agent follow-up; Suggest spawns the tool-result follow-up
    /// turn with the awaiting context kept from the approved call.
    fn activate_continue_prompt(&mut self, prompt_id: MessageId, choice: PostActionChoice) {
        self.history.resolve_continue_prompt(prompt_id, choice);
        match choice {
            PostActionChoice::ContinueReview => {
                self.awaiting = None;
                if !self.push_next_card() {
                    self.mode = Mode::Waiting;
                }
            }
            PostActionChoice::SuggestAnother => match self.awaiting.take() {
                Some(awaiting) => self.begin_followup_turn(
                    awaiting.system,
                    awaiting.user,
                    awaiting.assistant_text,
                    awaiting.tool_call_id,
                    awaiting.call,
                    awaiting.tool_result,
                ),
                None => {
                    self.mode = Mode::Ask;
                    self.start_next_pending();
                }
            },
        }
    }

    /// Editing a proposal's arguments: Esc returns to the dialogue (the
    /// selection stays `Modify`), Enter parses and runs the edit, and
    /// everything else edits the input text.
    fn handle_editing_key(&mut self, key: event::KeyEvent) {
        if self.handle_scroll_key(key) {
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Approving;
            }
            KeyCode::Enter => self.submit_modified_proposal(),
            _ => self.input.handle_key(key),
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
                let [history_area, bottom_area] =
                    Layout::vertical([Constraint::Min(0), Constraint::Length(3)])
                        .areas(frame.area());
                self.history.render(frame, history_area);
                self.input
                    .render_titled(frame, bottom_area, "Modify action");
            }
        }
        if self.dialog_open {
            self.render_deck_dialog(frame);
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
        frame.render_widget(Paragraph::new(status_line(status, Utc::now())), area);
    }

    fn render_guide_bar(&self, frame: &mut Frame, area: Rect) {
        let (text, title) = match self.mode {
            Mode::Waiting => (GUIDE_WAITING, "Review (graded)"),
            Mode::Approving => (GUIDE_APPROVING, "Tool approval"),
            Mode::PostApproval => (GUIDE_POST_APPROVAL, "Next step"),
            _ => (GUIDE_REVIEW, "Review"),
        };
        let bar = Paragraph::new(text)
            .style(Style::new().fg(Color::White))
            .block(Block::default().borders(Borders::ALL).title(title));
        frame.render_widget(bar, area);
    }

    fn render_deck_dialog(&self, frame: &mut Frame) {
        let popup = centered_popup(frame.area(), 30, 5);
        frame.render_widget(Clear, popup);
        let items: Vec<ListItem> = self
            .decks
            .iter()
            .map(|deck| {
                let is_active = self
                    .active_deck
                    .as_ref()
                    .is_some_and(|active| active.id == deck.id);
                if is_active {
                    ListItem::new(format!("● {}", deck.name))
                } else {
                    ListItem::new(deck.name.clone())
                }
            })
            .collect();
        let list = List::new(items)
            .highlight_style(Style::new().bg(Color::Blue).fg(Color::White))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title("Decks (/ to open)"),
            );
        let mut state = ratatui::widgets::ListState::default();
        state.select(Some(self.deck_selected));
        frame.render_stateful_widget(list, popup, &mut state);
    }
}

/// Spawn the producer thread for one agent turn: it builds a current-thread
/// tokio runtime, runs the turn (a plain [`srs_tui::agent::run_turn`], or
/// `run_turn_with_tool_result` answering `followup`), streams content
/// deltas as [`AgentEvent::Text`], and ends with `Done`/`Error`.
fn spawn_agent_turn(
    config: ProviderConfig,
    ctx: AgentCtx,
    followup: Option<(String, ToolCall, String)>,
    tx: Sender<AgentEvent>,
) {
    std::thread::spawn(move || {
        let outcome = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => {
                let sink_tx = tx.clone();
                runtime.block_on(async move {
                    let client = config.build_client();
                    let mut sink = |chunk: &str| {
                        let _ = sink_tx.send(AgentEvent::Text(chunk.to_string()));
                    };
                    match &followup {
                        Some((tool_call_id, call, result)) => {
                            srs_tui::agent::run_turn_with_tool_result(
                                &client,
                                &config.model,
                                &ctx.system,
                                &ctx.user,
                                &ctx.assistant_text,
                                tool_call_id,
                                call,
                                result,
                                &mut sink,
                            )
                            .await
                        }
                        None => {
                            srs_tui::agent::run_turn(
                                &client,
                                &config.model,
                                &ctx.system,
                                &ctx.user,
                                &mut sink,
                            )
                            .await
                        }
                    }
                })
            }
            Err(err) => Err(anyhow::Error::new(err)),
        };
        match outcome {
            Ok(outcome) => {
                let _ = tx.send(AgentEvent::Done(outcome));
            }
            Err(err) => {
                let _ = tx.send(AgentEvent::Error(format!(
                    "Provider error: {}",
                    truncate_error(&err)
                )));
            }
        }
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
            let _ = db.create_card(deck.id, &args.front, &args.back).await?;
            Ok(format!("Card added to '{}'", args.deck_name))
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
    for (translit, english) in TAMIL_VOCAB {
        db.create_card(deck_id, english, translit).await?;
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
            description: "Tamil words".to_string(),
        };
        let with_deck = build_system_prompt(Some(&deck), None);
        assert!(with_deck.contains("tamil-vocab"));
        assert!(with_deck.contains("Tamil words"));
        assert!(with_deck.contains("add_card"));
        assert!(with_deck.contains("deck_name=\"tamil-vocab\""));
        assert!(!with_deck.contains("current card"));
        assert!(with_deck.contains("Latin characters only"), "{with_deck}");

        let card = Card {
            id: "1".to_string(),
            front: Text::from("father"),
            back: Text::from("tandai"),
        };
        let with_card = build_system_prompt(Some(&deck), Some(&card));
        assert!(with_card.contains("front \"father\""), "{with_card}");
        assert!(with_card.contains("back \"tandai\""), "{with_card}");

        let bare = build_system_prompt(None, None);
        assert!(bare.contains("Latin characters only"), "{bare}");
        assert!(!bare.contains("currently studying"));
        assert!(!bare.contains("active deck"));
        assert!(!bare.contains("current card"));
    }

    /// The status line shows one chip per bucket on that bucket's color —
    /// the same red/yellow/green as the card's next-review thresholds —
    /// with black bold text and two spaces of padding inside each chip:
    /// three bg-colored segments directly adjacent, with no separator
    /// span between them, as one contiguous bar.
    #[test]
    fn status_line_colors_each_bucket_chip() {
        let now = Utc::now();
        let line = status_line(&make_status(2, 5, 7, None), now);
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
        let zeroed = status_line(&make_status(0, 0, 0, None), now);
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
        let line = status_line(&make_status(0, 0, 12, Some(now + Duration::days(3))), now);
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
        let line = status_line(&make_status(0, 0, 0, Some(now + Duration::hours(3))), now);
        assert_eq!(line.spans.len(), 4);
        assert_eq!(line.spans[3].content.to_string(), "  Next card due in 3h  ");
        assert_eq!(line.spans[3].style.bg, Some(Color::LightYellow));

        // Half an hour out: red, worded in minutes.
        let line = status_line(
            &make_status(0, 0, 0, Some(now + Duration::minutes(30))),
            now,
        );
        assert_eq!(line.spans.len(), 4);
        assert_eq!(
            line.spans[3].content.to_string(),
            "  Next card due in 30m  "
        );
        assert_eq!(line.spans[3].style.bg, Some(Color::LightRed));

        // Cards due now: the fourth chip stays hidden even with a
        // scheduled next card.
        let line = status_line(&make_status(1, 0, 0, Some(now + Duration::days(3))), now);
        assert_eq!(line.spans.len(), 3);

        // Completed deck with nothing scheduled ahead: three chips.
        let line = status_line(&make_status(0, 0, 0, None), now);
        assert_eq!(line.spans.len(), 3);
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
