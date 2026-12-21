//! Tamil vocab card review: grade with 1-4, Space for the next card.
//!
//! Review shows the card front with a key guide bar; Waiting shows the
//! graded card with a `SPACE next` hint. CardHelp and Ask swap the guide
//! bar for a text input. `/` in CardHelp/Ask pops a deck picker.

use std::io::{self, Stdout};

use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::{Constraint, Flex, Layout, Rect},
    style::{Color, Style},
    text::Text,
    widgets::{Block, Borders, Clear, List, ListItem, Paragraph},
    Frame,
};
use srs_tui::chat::{
    card::{Card, CardReviewPhase, CardReviewState, Rating},
    chat_history::ChatHistory,
    chat_input::ChatInput,
    message::Message,
};

const GREETING: &str =
    "Hello! I can quiz you, answer questions about your cards, or draft new ones.";

const GUIDE_REVIEW: &str = "1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";
const GUIDE_WAITING: &str =
    "SPACE next · 1 AGAIN · 2 HARD · 3 GOOD · 4 EASY · ? help · ESC exit";

const HELP_TEXT: &str = "Help: 1-4 grade the card · Space shows the next card · \
    / picks a deck · Esc asks a question · Ctrl-C quits. Type below and press Enter.";

const ASK_TEXT: &str = "Ask about your Tamil cards below. Press '/' to pick a deck.";

const DECK_NAME: &str = "tamil-vocab";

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
    deck: Vec<Card>,
    deck_pos: usize,
    dialog_open: bool,
}

/// Demo deck with English fronts for recall (prototype).
///
/// Tamil script is dropped for now to avoid terminal shaping issues;
/// fronts are single-line ASCII English glosses, backs are ASCII
/// transliterations to recall.
fn build_tamil_deck() -> Vec<Card> {
    let words = [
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
    words
        .iter()
        .enumerate()
        .map(|(i, (translit, english))| Card {
            id: format!("tamil-{i}"),
            front: Text::from(english.to_string()),
            back: Text::from(translit.to_string()),
        })
        .collect()
}

impl App {
    fn current_card(&self) -> Card {
        self.deck[(self.deck_pos + self.deck.len() - 1) % self.deck.len()].clone()
    }

    fn build_app() -> Self {
        let deck = build_tamil_deck();
        let first = deck[0].clone();
        let mut history = ChatHistory::new([
            Message::new_assistant(GREETING.to_string()),
            Message::new_card_review(CardReviewState {
                card: first.clone(),
                phase: CardReviewPhase::Prompting,
            }),
        ]);
        history.scroll_to_bottom();
        Self {
            history,
            input: ChatInput::default(),
            mode: Mode::Review,
            deck_pos: 1,
            deck,
            dialog_open: false,
        }
    }

    fn push_next_card(&mut self) {
        let card = self.deck[self.deck_pos % self.deck.len()].clone();
        self.deck_pos = self.deck_pos.wrapping_add(1);
        self.history.push_card_review(CardReviewState {
            card,
            phase: CardReviewPhase::Prompting,
        });
        self.mode = Mode::Review;
    }

    fn grade_current(&mut self, rating: Rating) {
        if self.history.grade_current_card(rating) {
            self.mode = Mode::Waiting;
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

    fn open_deck_dialog(&mut self) {
        self.dialog_open = true;
    }

    fn pick_deck(&mut self) {
        self.dialog_open = false;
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
        self.history
            .push_assistant_message(format!("Good question about {question:?}. Let's keep reviewing after this."));
    }

    /// Push a quoted iMessage-style reply about the card under review.
    fn ask_question_about_current_card(&mut self, question: Text<'static>) {
        self.history
            .push_card_question(self.current_card(), question);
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
        let items = [ListItem::new(DECK_NAME)];
        let list = List::new(items)
            .highlight_style(Style::new().bg(Color::Blue).fg(Color::White))
            .block(Block::default().borders(Borders::ALL).title("Decks (/ to open)"));
        let mut state = ratatui::widgets::ListState::default();
        state.select(Some(0));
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

fn main() -> Result<()> {
    let stdout = io::stdout();
    let mut terminal = init_terminal(stdout)?;
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_hook(info);
    }));

    let result = run(&mut terminal);

    restore_terminal(&mut terminal);
    result
}

fn init_terminal(stdout: Stdout) -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = stdout;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    Terminal::new(CrosstermBackend::new(stdout)).map_err(anyhow::Error::from)
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let mut app = App::build_app();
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
