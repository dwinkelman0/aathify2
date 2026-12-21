//! Tamil vocab card review over a temp Postgres database.
//!
//! Startup creates a throwaway database (dropped again on exit), applies the
//! Flyway migrations straight from `flyway/migrations/`, and seeds the demo
//! deck; the next card, deck list, and review writes then all go through
//! SQL. Review shows the card front with a key guide bar; Waiting shows the
//! graded card with a `SPACE next` hint. CardHelp and Ask swap the guide
//! bar for a text input. `/` in CardHelp/Ask pops a deck picker.
//!
//! The admin connection comes from `AATHIFY_ADMIN_DATABASE_URL`, else from
//! `DATABASE_URL` with its database path swapped for `postgres`, else a
//! localhost default. Connection URLs are never printed.

use std::{
    future::Future,
    io::{self, Stdout},
    path::PathBuf,
    pin::Pin,
    time::Instant,
};

use anyhow::{anyhow, Context, Result};
use chrono::Utc;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::Text,
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph},
    Frame, Terminal,
};
use serde_json::json;
use srs_db::{DbSession, Deck, DueCard, ReviewInput};
use srs_tui::chat::{
    card::{Card, CardReviewPhase, CardReviewState, Rating},
    chat_history::ChatHistory,
    chat_input::ChatInput,
    message::Message,
};
use tokio::runtime::Handle;
use tokio_postgres::NoTls;
use uuid::Uuid;

const GREETING: &str =
    "Hello! I can quiz you, answer questions about your cards, or draft new ones.";

const GUIDE_REVIEW: &str = "1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_WAITING: &str = "SPACE next · 1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";

const HELP_TEXT: &str = "Help: 1-4 grade the card · Space shows the next card · \
    / picks a deck · Esc asks a question · Ctrl-C quits. Type below and press Enter.";

const ASK_TEXT: &str = "Ask about your Tamil cards below. Press '/' to pick a deck.";

const DECK_NAME: &str = "tamil-vocab";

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
    /// Card under review (the last one seen when none is due), kept for
    /// question context and the grade write.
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
    fn build_app(db: DbSession, handle: Handle, deck_id: Uuid, temp_db_url: String) -> Self {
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
            current: None,
            card_shown_at: Instant::now(),
            pending_review_id: Uuid::nil(),
            decks: Vec::new(),
            deck_selected: 0,
            dialog_open: false,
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

    /// Load the next due card from the database and push its review bubble.
    /// An empty due queue posts an info bubble and leaves the mode alone. A
    /// dropped connection gets one reconnect+retry; a failing reconnect
    /// latches `db_down`, after which this is a no-op.
    fn push_next_card(&mut self) {
        if self.db_down {
            return;
        }
        let deck_id = self.deck_id;
        let card = match self
            .db_with_retry(|db| Box::pin(async move { db.next_due_card(deck_id).await }))
        {
            DbOutcome::Success(card) => card,
            DbOutcome::Down => return,
            DbOutcome::Failed(err) => {
                self.history.push_info_message(format!(
                    "Could not load the next card: {}",
                    truncate_error(&err)
                ));
                return;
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
                });
                self.mode = Mode::Review;
            }
            None => {
                self.history
                    .push_info_message(String::from("No cards due in this deck right now."));
            }
        }
    }

    /// Grade the shown card: plan the interval/ease in SQL, write the review
    /// row, then flip the bubble to its graded phase. A dropped connection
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
        let plan = match self
            .db_with_retry(|db| Box::pin(async move { db.plan_review(card_id, code).await }))
        {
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
        if !self.history.grade_current_card(rating) {
            return;
        }
        self.mode = Mode::Waiting;
    }

    fn enter_help(&mut self) {
        if self.mode == Mode::CardHelp {
            return;
        }
        self.mode = Mode::CardHelp;
        self.history.push_assistant_message(HELP_TEXT.to_string());
    }

    fn enter_ask(&mut self) {
        if self.mode == Mode::Ask {
            return;
        }
        self.mode = Mode::Ask;
        self.history.push_assistant_message(ASK_TEXT.to_string());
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

    fn pick_deck(&mut self) {
        self.dialog_open = false;
        let Some(deck) = self.decks.get(self.deck_selected) else {
            return;
        };
        self.deck_id = deck.id;
        self.push_next_card();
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
        if self.mode == Mode::CardHelp {
            self.ask_question_about_current_card(Text::from(question.clone()));
        } else {
            self.history.submit_user_message(lines);
        }
        self.history.push_assistant_message(format!(
            "Good question about {question:?}. Let's keep reviewing after this."
        ));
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
            KeyCode::Char(' ') | KeyCode::Enter => self.push_next_card(),
            KeyCode::Char('?') => self.enter_help(),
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

    fn render(&mut self, frame: &mut Frame) {
        let [history_area, bottom_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(frame.area());
        self.history.render(frame, history_area);
        match self.mode {
            Mode::Review | Mode::Waiting => self.render_guide_bar(frame, bottom_area),
            Mode::CardHelp | Mode::Ask => self.input.render(frame, bottom_area),
        }
        if self.dialog_open {
            self.render_deck_dialog(frame);
        }
    }

    fn render_guide_bar(&self, frame: &mut Frame, area: Rect) {
        let (text, title) = if self.mode == Mode::Waiting {
            (GUIDE_WAITING, "Review (graded)")
        } else {
            (GUIDE_REVIEW, "Review")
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
            .map(|deck| ListItem::new(deck.name.clone()))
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
    let deck_id = db.create_deck(DECK_NAME, None).await?;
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
fn run_ui(db: DbSession, handle: Handle, deck_id: Uuid, temp_db_url: String) -> Result<()> {
    let mut terminal = init_terminal(io::stdout())?;
    let mut app = App::build_app(db, handle, deck_id, temp_db_url);
    let result = run(&mut terminal, &mut app);
    restore_terminal(&mut terminal);
    result
}

fn main() -> Result<()> {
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
    let handle = runtime.handle().clone();
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_hook(info);
    }));

    let task = runtime.spawn_blocking(move || run_ui(db, handle, deck_id, temp_db_url));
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
        terminal.draw(|frame| app.render(frame))?;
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
