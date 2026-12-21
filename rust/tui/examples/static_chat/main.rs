//! Minimal static chat demo: type into the input box, ESC quits.

use std::io::{self, Stdout};

use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    backend::CrosstermBackend,
    text::{Line, Text},
    Terminal,
};
use srs_tui::chat::{
    card::{Card, CardReviewPhase, CardReviewState, Rating},
    chat_view::ChatView,
    message::Message,
};

/// Fixed assistant greeting shown in the single bubble.
const GREETING: &str =
    "Hello! I can quiz you, answer questions about your cards, or draft new ones.";

fn main() -> Result<()> {
    let stdout = io::stdout();
    let mut terminal = init_terminal(stdout)?;
    // Restore the terminal even on panic.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        default_hook(info);
    }));

    let run_result = run(&mut terminal);

    restore_terminal(&mut terminal);
    run_result
}

fn init_terminal(stdout: Stdout) -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = stdout;
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    Terminal::new(CrosstermBackend::new(stdout)).map_err(anyhow::Error::from)
}

/// Single sample card reused across review phases so they are comparable.
fn sample_card() -> Card {
    Card {
        id: "sample-card".to_string(),
        front: Text::from("What is spaced repetition?"),
        back: Text::from("A study technique that schedules reviews at increasing intervals."),
    }
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let mut view = ChatView::new(vec![
        Message::new_assistant(GREETING.to_string()),
        Message::new_info("This is an info message.".to_string()),
        Message::new_user(vec![Line::from("I'm confused ... pls help")]),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Prompting,
            next_interval_days: None,
        }),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Revealed,
            next_interval_days: None,
        }),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Graded(Rating::Again),
            next_interval_days: None,
        }),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Graded(Rating::Hard),
            next_interval_days: None,
        }),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Graded(Rating::Good),
            next_interval_days: None,
        }),
        Message::new_card_review(CardReviewState {
            card: sample_card(),
            phase: CardReviewPhase::Graded(Rating::Easy),
            next_interval_days: None,
        }),
    ]);
    loop {
        terminal.draw(|frame| view.render(frame))?;
        match event::read()? {
            Event::Key(key) => {
                if key.code == KeyCode::Esc
                    || ((key.code == KeyCode::Char('c') || key.code == KeyCode::Char('d'))
                        && key.modifiers.contains(KeyModifiers::CONTROL))
                {
                    break;
                }
                view.handle_key(Event::Key(key));
            }
            Event::Mouse(mouse) => {
                view.handle_key(Event::Mouse(mouse));
            }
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
