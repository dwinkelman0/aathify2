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
    io::{self, Stdout},
    path::PathBuf,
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
use srs_db::{
    create_database, drop_database, replace_dbname, DbSession, Deck, DueCard, ReviewInput,
};
use srs_tui::chat::{
    card::{Card, CardReviewPhase, CardReviewState, Rating},
    chat_history::ChatHistory,
    chat_input::ChatInput,
    message::Message,
};
use tokio::runtime::Handle;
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
    deck_id: Uuid,
    /// Card under review (the last one seen when none is due), kept for
    /// question context and the grade write.
    current: Option<DueCard>,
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

/// Map a UI rating to its review-row values: the 1..=4 rating code and the
/// follow-up interval in days. Minimal fixed steps so a graded card leaves
/// the due queue; real FSRS-style scheduling is later work.
fn review_plan(rating: Rating) -> (i16, f64) {
    match rating {
        Rating::Again => (1, 0.01),
        Rating::Hard => (2, 1.0),
        Rating::Good => (3, 3.0),
        Rating::Easy => (4, 7.0),
    }
}

impl App {
    fn build_app(db: DbSession, handle: Handle, deck_id: Uuid) -> Self {
        let mut history = ChatHistory::new([Message::new_assistant(GREETING.to_string())]);
        history.scroll_to_bottom();
        let mut app = Self {
            history,
            input: ChatInput::default(),
            mode: Mode::Waiting,
            db,
            handle,
            deck_id,
            current: None,
            decks: Vec::new(),
            deck_selected: 0,
            dialog_open: false,
        };
        app.push_next_card();
        app
    }

    /// Load the next due card from the database and push its review bubble.
    /// An empty due queue posts an info bubble and leaves the mode alone.
    fn push_next_card(&mut self) {
        match self.handle.block_on(self.db.next_due_card(self.deck_id)) {
            Ok(Some(card)) => {
                self.current = Some(card.clone());
                self.history.push_card_review(CardReviewState {
                    card: card_from_due(&card),
                    phase: CardReviewPhase::Prompting,
                });
                self.mode = Mode::Review;
            }
            Ok(None) => {
                self.history
                    .push_info_message(String::from("No cards due in this deck right now."));
            }
            Err(err) => {
                self.history
                    .push_info_message(format!("Could not load the next card: {err:#}"));
            }
        }
    }

    /// Grade the shown card: flip the review bubble to its graded phase, then
    /// write the review row so the card leaves the due queue (minimal fixed
    /// intervals; real scheduling is later work).
    fn grade_current(&mut self, rating: Rating) {
        let Some(card) = self.current.clone() else {
            return;
        };
        let (code, interval) = review_plan(rating);
        if !self.history.grade_current_card(rating) {
            return;
        }
        self.mode = Mode::Waiting;
        let review = ReviewInput {
            review_id: Uuid::new_v4(),
            card_id: card.id,
            reviewed_at: Utc::now(),
            rating: code,
            requested_retention: 0.9,
            interval_before: card.interval_days,
            interval_after: interval,
            ease_before: card.ease_factor,
            ease_after: card.ease_factor,
            stability_before: None,
            stability_after: None,
            difficulty_before: None,
            difficulty_after: None,
            duration_ms: 0,
            metadata: json!({}),
            origin_node_id: None,
        };
        if let Err(err) = self.handle.block_on(self.db.push_review(review)) {
            self.history
                .push_info_message(format!("Could not save the review: {err:#}"));
        }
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

/// Admin connection URL for the temp-database lifecycle.
fn resolve_admin_url() -> String {
    if let Some(url) = non_empty_env("AATHIFY_ADMIN_DATABASE_URL") {
        return url;
    }
    if let Some(url) = non_empty_env("DATABASE_URL") {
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
    Err(anyhow!(
        "flyway/migrations not found in cwd ancestors"
    ))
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
        return Err(anyhow!(
            "no *.sql migrations found in {}",
            dir.display()
        ));
    }
    Ok(files)
}

/// Create the temp database, apply the Flyway migrations, and seed the demo
/// deck. Returns the session plus the seeded deck id.
async fn setup_session(admin_url: &str, temp_name: &str) -> Result<(DbSession, Uuid)> {
    // A crashed run may have left a same-named database behind (pids recycle).
    let _ = drop_database(admin_url, temp_name).await;
    let temp_url = create_database(admin_url, temp_name)
        .await
        .context("create temp database")?;
    let db = DbSession::connect(&temp_url)
        .await
        .context("connect temp database")?;
    let migrations = migration_files()?;
    for path in migrations {
        let sql = std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
        db.apply_migration_sql(&sql)
            .await
            .with_context(|| format!("apply migration {}", path.display()))?;
    }
    let deck_id = db.create_deck(DECK_NAME, None).await?;
    for (translit, english) in TAMIL_VOCAB {
        db.create_card(deck_id, english, translit).await?;
    }
    Ok((db, deck_id))
}

/// Best-effort temp-database cleanup; a failure warns on stderr, not fatally.
fn drop_temp_database(runtime: &tokio::runtime::Runtime, admin_url: &str, temp_name: &str) {
    if let Err(err) = runtime.block_on(drop_database(admin_url, temp_name)) {
        eprintln!("card_review: could not drop temp database {temp_name}: {err:#}");
    }
}

/// Enter the alternate screen, run the review loop, restore the terminal.
fn run_ui(db: DbSession, handle: Handle, deck_id: Uuid) -> Result<()> {
    let mut terminal = init_terminal(io::stdout())?;
    let mut app = App::build_app(db, handle, deck_id);
    let result = run(&mut terminal, &mut app);
    restore_terminal(&mut terminal);
    result
}

fn main() -> Result<()> {
    let admin_url = resolve_admin_url();
    let temp_name = format!("aathify_cards_{}", std::process::id());
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (db, deck_id) = match runtime.block_on(setup_session(&admin_url, &temp_name)) {
        Ok(setup) => setup,
        Err(err) => {
            drop_temp_database(&runtime, &admin_url, &temp_name);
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

    let task = runtime.spawn_blocking(move || run_ui(db, handle, deck_id));
    let join = runtime.block_on(task);
    // The temp database is dropped however the UI ended, panics included.
    drop_temp_database(&runtime, &admin_url, &temp_name);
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
