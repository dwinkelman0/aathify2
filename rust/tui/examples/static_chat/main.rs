//! Minimal static chat demo: draw one assistant bubble, quit on any key.

use std::io::{self, Stdout};

use anyhow::Result;
use crossterm::{
    event::{self, Event},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{backend::CrosstermBackend, Terminal};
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
        let _ = execute!(io::stdout(), LeaveAlternateScreen);
        default_hook(info);
    }));

    let result = run(&mut terminal);

    restore_terminal(&mut terminal);
    result
}

fn init_terminal(stdout: Stdout) -> Result<Terminal<CrosstermBackend<Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = stdout;
    execute!(stdout, EnterAlternateScreen)?;
    Terminal::new(CrosstermBackend::new(stdout)).map_err(anyhow::Error::from)
}

fn run(terminal: &mut Terminal<CrosstermBackend<Stdout>>) -> Result<()> {
    let view = ChatView::new(vec![
        Message {
            content: MessageContent::AssistantResponse(GREETING.to_string()),
        },
        Message {
            content: MessageContent::UserRequest("I'm confused ... pls help".into()),
        },
    ]);
    loop {
        terminal.draw(|frame| frame.render_widget(&view, frame.area()))?;
        // Any keypress quits.
        if matches!(event::read()?, Event::Key(_)) {
            break;
        }
    }
    Ok(())
}

fn restore_terminal(terminal: &mut Terminal<CrosstermBackend<Stdout>>) {
    let _ = disable_raw_mode();
    let _ = execute!(terminal.backend_mut(), LeaveAlternateScreen);
    let _ = terminal.show_cursor();
}
