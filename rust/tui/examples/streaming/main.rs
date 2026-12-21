//! Standalone streaming prototype: no network, no provider, no DB.
//!
//! Type below and press Enter. The app echoes your message, then animates a
//! canned multi-sentence reply word by word into a `StreamingBubble`, paced by
//! a producer thread over an `mpsc` channel. Submits typed mid-stream are
//! queued and start in order once the current stream finishes. Ctrl-C quits.

use std::{
    collections::VecDeque,
    io::{self, Stdout},
    sync::mpsc::{self, Receiver},
    time::Duration,
};

use anyhow::Result;
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::{
    Terminal,
    backend::CrosstermBackend,
    layout::Constraint,
    layout::Layout,
    text::Line,
    Frame,
};
use srs_tui::chat::{
    chat_history::ChatHistory, chat_input::ChatInput, message::Message,
    message::MessageId,
};

const GREETING: &str =
    "Hello! Ask me anything below and I'll stream back a canned reply, one word at a time.";

enum UiEvent {
    Submit(String),
}

struct ActiveStream {
    id: MessageId,
    rx: Receiver<String>,
    pending: VecDeque<UiEvent>,
}

struct App {
    history: ChatHistory,
    input: ChatInput,
    stream: Option<ActiveStream>,
}

impl App {
    fn build_app() -> Self {
        let mut history = ChatHistory::new([Message::new_assistant(GREETING.to_string())]);
        history.scroll_to_bottom();
        Self {
            history,
            input: ChatInput::default(),
            stream: None,
        }
    }

    fn canned_words(question: &str) -> Vec<String> {
        let reply = format!(
            "Good question about {question:?}. Here is a canned answer that arrives one word at a \
             time, so you can watch the streaming bubble grow. When the last word lands, the \
             cursor disappears and the message is done."
        );
        reply
            .split_whitespace()
            .enumerate()
            .map(|(i, word)| {
                if i == 0 {
                    word.to_string()
                } else {
                    format!(" {word}")
                }
            })
            .collect()
    }

    /// Starts a new stream: spawns a producer thread that paces the canned
    /// reply word by word, and tracks the streaming bubble by its message id.
    fn begin_stream(&mut self, question: &str) {
        let (tx, rx) = mpsc::channel();
        let words = Self::canned_words(question);
        std::thread::spawn(move || {
            for word in words {
                if tx.send(word).is_err() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(90));
            }
        });
        let id = self.history.push_streaming_message();
        self.stream = Some(ActiveStream {
            id,
            rx,
            pending: VecDeque::new(),
        });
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
        if let Some(stream) = self.stream.as_mut() {
            stream.pending.push_back(UiEvent::Submit(question));
        } else {
            self.history.submit_user_message(lines);
            self.begin_stream(&question);
        }
    }

    /// Drains the active stream's channel into its bubble. When the producer
    /// disconnects, the stream is finished and the first queued submit (if
    /// any) starts the next stream; the rest carry over to the new stream.
    fn tick_stream(&mut self) {
        let Some(stream) = self.stream.take() else {
            return;
        };
        let ActiveStream {
            id,
            rx,
            mut pending,
        } = stream;
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(chunk) => {
                    self.history.append_to_streaming(id, &chunk);
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            self.history.finish_streaming(id);
            drop(rx);
            if let Some(UiEvent::Submit(question)) = pending.pop_front() {
                self.history
                    .submit_user_message(vec![Line::from(question.clone())]);
                self.begin_stream(&question);
                if let Some(active) = self.stream.as_mut() {
                    active.pending = pending;
                }
            }
        } else {
            self.stream = Some(ActiveStream { id, rx, pending });
        }
    }

    /// Handle a key event. Returns true when the app should quit.
    fn handle_key(&mut self, key: event::KeyEvent) -> bool {
        if (key.code == KeyCode::Char('c') || key.code == KeyCode::Char('d'))
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            return true;
        }
        match key.code {
            KeyCode::Enter => self.submit_input(),
            KeyCode::PageUp => self.history.scroll_up(5),
            KeyCode::PageDown => self.history.scroll_down(5),
            _ => self.input.handle_key(key),
        }
        false
    }

    fn render(&mut self, frame: &mut Frame) {
        let [history_area, input_area] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(3)]).areas(frame.area());
        self.history.render(frame, history_area);
        self.input.render(frame, input_area);
    }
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
        app.tick_stream();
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
