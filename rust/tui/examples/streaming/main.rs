//! Streaming prototype: streams answers from a real AI provider.
//!
//! Type below and press Enter. The app echoes your message, then streams the
//! provider's answer token by token into a `StreamingBubble`, driven by a
//! producer thread over an `mpsc` channel. Submits typed mid-stream are
//! queued and start in order once the current stream finishes. Ctrl-C quits.
//!
//! The API key comes from `OPENCODE_API_KEY` — set in the environment or in
//! a `keys.env` file in the working directory or its ancestors (loaded once
//! at startup, never overriding an existing environment variable).
//! `OPENCODE_BASE_URL` and `OPENCODE_MODEL` override the endpoint and model
//! (defaults: the Go inference base `https://opencode.ai/inference/go/openai/v1`
//! and `glm-5.3`, a Chat Completions model this key's subscription covers).
//! The key is never printed or logged.

use std::{
    collections::VecDeque,
    fmt::Display,
    io::{self, Stdout},
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    time::Duration,
};

use anyhow::Result;
use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestUserMessageArgs,
        CreateChatCompletionRequest, CreateChatCompletionRequestArgs,
    },
    Client,
};
use crossterm::{
    event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyModifiers},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures::StreamExt;
use ratatui::{
    backend::CrosstermBackend, layout::Constraint, layout::Layout, text::Line, Frame, Terminal,
};
use srs_tui::chat::{
    chat_history::ChatHistory, chat_input::ChatInput, message::Message, message::MessageId,
};

const GREETING: &str =
    "Hello! Ask me anything below and I'll stream the provider's answer as it arrives.";

/// Cap on provider error text shown in an info bubble, so a verbose failure
/// cannot flood the UI. Large enough to keep a provider's actionable message
/// intact — e.g. a quota guidance note runs past 300 chars.
const MAX_ERROR_CHARS: usize = 600;

/// Header the Go inference base requires on every request; the balance-billed
/// base ignores it.
const SESSION_HEADER: &str = "x-opencode-session";

enum UiEvent {
    Submit(String),
}

/// One delta arriving from the provider stream, or the failure that ended it.
enum StreamToken {
    Text(String),
    Error(String),
}

/// Provider settings for one streamed request.
struct ProviderConfig {
    api_key: String,
    base_url: String,
    model: String,
}

impl ProviderConfig {
    fn from_env() -> Result<ProviderConfig, String> {
        let api_key = std::env::var("OPENCODE_API_KEY").unwrap_or_default();
        if api_key.trim().is_empty() {
            return Err(String::from(
                "OPENCODE_API_KEY is not set (env or keys.env); streaming unavailable",
            ));
        }
        let base_url = std::env::var("OPENCODE_BASE_URL").unwrap_or_else(|_| {
            // Go-subscription base (this key's scope). Keys billed from a
            // workspace balance use `https://opencode.ai/inference/openai/v1`
            // instead; free-tier models are only served inside OpenCode.
            String::from("https://opencode.ai/inference/go/openai/v1")
        });
        let model = std::env::var("OPENCODE_MODEL").unwrap_or_else(|_| String::from("glm-5.3"));
        Ok(ProviderConfig {
            api_key,
            base_url,
            model,
        })
    }
}

struct ActiveStream {
    id: MessageId,
    rx: Receiver<StreamToken>,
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

    /// Starts a new stream: spawns the producer thread that streams the
    /// provider's answer, and tracks the streaming bubble by its message id.
    fn begin_stream(&mut self, question: &str, config: ProviderConfig) {
        let (tx, rx) = mpsc::channel();
        spawn_provider_stream(config, question.to_string(), tx);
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
            self.start_stream_or_info(&question);
        }
    }

    /// Start streaming a provider answer for a question whose user bubble is
    /// already in the history. When the provider is not configured, surface
    /// an info bubble instead of streaming. Returns true when a stream was
    /// started.
    fn start_stream_or_info(&mut self, question: &str) -> bool {
        match ProviderConfig::from_env() {
            Ok(config) => {
                self.begin_stream(question, config);
                true
            }
            Err(message) => {
                self.history.push_info_message(message);
                false
            }
        }
    }

    /// Drains the active stream's channel into its bubble. `Text` tokens
    /// append to the bubble; an `Error` token fails the stream — finishing
    /// the bubble and posting the error below it — a producer disconnect
    /// merely finishes it, and either way the queued submits then resolve
    /// in order.
    fn tick_stream(&mut self) {
        let Some(stream) = self.stream.take() else {
            return;
        };
        let ActiveStream { id, rx, pending } = stream;
        let mut ended = false;
        loop {
            match rx.try_recv() {
                Ok(StreamToken::Text(chunk)) => {
                    self.history.append_to_streaming(id, &chunk);
                }
                Ok(StreamToken::Error(message)) => {
                    self.history.fail_streaming(id, message);
                    ended = true;
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.history.finish_streaming(id);
                    ended = true;
                    break;
                }
            }
        }
        if !ended {
            self.stream = Some(ActiveStream { id, rx, pending });
            return;
        }
        drop(rx);
        self.drain_pending_submits(pending);
    }

    /// Resolve queued submits once a stream ends: each pushes its user bubble
    /// and either starts the next stream — the rest of the queue carries over
    /// to it — or surfaces an info bubble when the provider is not
    /// configured, in which case draining continues in the same tick.
    fn drain_pending_submits(&mut self, mut pending: VecDeque<UiEvent>) {
        while let Some(UiEvent::Submit(question)) = pending.pop_front() {
            self.history
                .submit_user_message(vec![Line::from(question.clone())]);
            if self.start_stream_or_info(&question) {
                if let Some(active) = self.stream.as_mut() {
                    active.pending = pending;
                }
                return;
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

/// Spawn the producer thread for one question. It builds a current-thread
/// tokio runtime, streams the provider's answer over `tx`, and exits;
/// dropping `tx` on exit ends the stream, just like a producer that runs out
/// of words.
fn spawn_provider_stream(config: ProviderConfig, question: String, tx: Sender<StreamToken>) {
    std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                let _ = tx.send(StreamToken::Error(provider_error_message(&err)));
                return;
            }
        };
        runtime.block_on(stream_provider_answer(config, question, tx));
    });
}

/// Stream one provider answer over `tx`, delta by delta, until the stream
/// ends or the UI stops listening. Any failure is reported as a single
/// `Error` token.
async fn stream_provider_answer(config: ProviderConfig, question: String, tx: Sender<StreamToken>) {
    let openai_config = match OpenAIConfig::new()
        .with_api_key(config.api_key)
        .with_api_base(config.base_url)
        .with_header(SESSION_HEADER, build_session_id())
    {
        Ok(config) => config,
        Err(err) => {
            let _ = tx.send(StreamToken::Error(provider_error_message(&err)));
            return;
        }
    };
    let client = Client::with_config(openai_config);
    let request = match build_request(&config.model, question) {
        Ok(request) => request,
        Err(message) => {
            let _ = tx.send(StreamToken::Error(message));
            return;
        }
    };
    let mut chunks = match client.chat().create_stream(request).await {
        Ok(chunks) => chunks,
        Err(err) => {
            let _ = tx.send(StreamToken::Error(provider_error_message(&err)));
            return;
        }
    };
    while let Some(chunk) = chunks.next().await {
        match chunk {
            Ok(response) => {
                let Some(text) = response
                    .choices
                    .first()
                    .and_then(|choice| choice.delta.content.as_deref())
                    .filter(|text| !text.is_empty())
                else {
                    continue;
                };
                if tx.send(StreamToken::Text(text.to_string())).is_err() {
                    return; // UI dropped this stream; stop asking the provider.
                }
            }
            Err(err) => {
                let _ = tx.send(StreamToken::Error(provider_error_message(&err)));
                return;
            }
        }
    }
}

/// Assemble the chat completion request for one question.
fn build_request(model: &str, question: String) -> Result<CreateChatCompletionRequest, String> {
    CreateChatCompletionRequestArgs::default()
        .model(model)
        .messages([
            ChatCompletionRequestSystemMessageArgs::default()
                .content("You are a helpful assistant.")
                .build()
                .map_err(provider_error_message)?
                .into(),
            ChatCompletionRequestUserMessageArgs::default()
                .content(question)
                .build()
                .map_err(provider_error_message)?
                .into(),
        ])
        .stream(true)
        .build()
        .map_err(provider_error_message)
}

/// Format a provider failure for the info bubble, truncated to
/// [`MAX_ERROR_CHARS`]. The API key is never part of the message.
fn provider_error_message(err: impl Display) -> String {
    format!("Provider error: {err}")
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect()
}

/// Build the per-run value for [`SESSION_HEADER`]: the gateway accepts any
/// stable string and uses it to route a session's requests efficiently.
fn build_session_id() -> String {
    format!("srs-tui-{}", std::process::id())
}

/// Load `keys.env` from the working directory or its ancestors into the
/// environment, without overriding keys that are already set. Missing file or
/// read failures are silently ignored: the environment simply stays as-is.
fn load_keys_env() {
    let Some(path) = find_keys_env() else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    for (key, value) in parse_keys_env(&text) {
        if std::env::var_os(&key).is_none() {
            std::env::set_var(key, value);
        }
    }
}

/// Locate `keys.env` in the working directory, walking up to four levels of
/// ancestors.
fn find_keys_env() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    for _ in 0..=4 {
        let candidate = dir.join("keys.env");
        if candidate.is_file() {
            return Some(candidate);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// Parse KEY=VALUE lines from a `keys.env` file: blank lines and `#` comments
/// are skipped, surrounding whitespace is trimmed, and matching quotes around
/// the value are stripped. Lines without `=` are ignored.
fn parse_keys_env(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let (key, value) = line.split_once('=')?;
            let key = key.trim();
            if key.is_empty() {
                return None;
            }
            Some((key.to_string(), strip_quotes(value.trim())))
        })
        .collect()
}

/// Strip one pair of matching quotes around a value, if present.
fn strip_quotes(value: &str) -> String {
    let has_matching_quotes = value.len() >= 2
        && ((value.starts_with('"') && value.ends_with('"'))
            || (value.starts_with('\'') && value.ends_with('\'')));
    if has_matching_quotes {
        value[1..value.len() - 1].to_string()
    } else {
        value.to_string()
    }
}

fn main() -> Result<()> {
    load_keys_env();
    let stdout = io::stdout();
    let mut terminal = init_terminal(stdout)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_keys_env_trims_and_skips_noise() {
        // A fake key only: real secrets never appear in tests.
        let text = "\
# top comment
OPENCODE_FAKE_KEY=\"sk-fake-test-value\"
  SPACED_KEY =  unquoted value  

no_equals_sign
EMPTY=
# trailing comment
";
        let pairs = parse_keys_env(text);
        assert_eq!(
            pairs,
            vec![
                (
                    String::from("OPENCODE_FAKE_KEY"),
                    String::from("sk-fake-test-value"),
                ),
                (String::from("SPACED_KEY"), String::from("unquoted value")),
                (String::from("EMPTY"), String::from("")),
            ]
        );
    }
}
