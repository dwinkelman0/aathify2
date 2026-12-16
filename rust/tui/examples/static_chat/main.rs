//! Minimal static chat demo: type into the input box, ESC quits.

use std::io::{self, Stdout};

use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, text::Line, Terminal};
use srs_tui::chat::{
    chat_view::ChatView,
    message::{Message, MessageContent},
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
    let mut view = ChatView::new(vec![
        Message {
            content: MessageContent::AssistantResponse(GREETING.to_string()),
        },
        Message {
            content: MessageContent::UserRequest(vec![Line::from("I'm confused ... pls help")]),
        },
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
