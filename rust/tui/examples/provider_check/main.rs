//! Standalone provider check: one streaming chat request against the real AI
//! provider, with every delta printed to stdout as it arrives. No TUI.
//!
//! Usage: `cargo run -q -p srs-tui --example provider_check -- [prompt]`
//! (arguments are joined into the prompt; without one, a default is sent).
//!
//! The API key comes from `OPENCODE_API_KEY` — set in the environment or in
//! a `keys.env` file in the working directory or its ancestors (loaded once
//! at startup, never overriding an existing environment variable). A missing
//! key exits with code 2; a provider failure prints the status and message to
//! stderr and exits with code 1. `OPENCODE_BASE_URL` and `OPENCODE_MODEL`
//! override the endpoint and model (defaults: the Go inference base
//! `https://opencode.ai/inference/go/openai/v1` and `glm-5.3`, a Chat
//! Completions model this key's subscription covers). The key is never printed.

use std::{fmt::Display, io::Write, path::PathBuf};

use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestUserMessageArgs,
        CreateChatCompletionRequest, CreateChatCompletionRequestArgs,
    },
    Client,
};
use futures::StreamExt;

/// Prompt sent when no argument is given.
const DEFAULT_PROMPT: &str = "Say hello in one short sentence.";

/// Cap on provider error text printed to stderr, so a verbose failure cannot
/// flood the terminal. Large enough to keep a provider's actionable message
/// intact — e.g. a quota guidance note runs past 300 chars.
const MAX_ERROR_CHARS: usize = 600;

/// Header the Go inference base requires on every request; the balance-billed
/// base ignores it.
const SESSION_HEADER: &str = "x-opencode-session";

/// Provider settings for the check.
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
                "OPENCODE_API_KEY is not set (env or keys.env); provider check unavailable",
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

fn main() {
    load_keys_env();
    let prompt = collect_prompt_arg();
    let config = match ProviderConfig::from_env() {
        Ok(config) => config,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    if let Err(message) = runtime.block_on(stream_answer(config, &prompt)) {
        eprintln!("{message}");
        std::process::exit(1);
    }
    println!();
}

/// Join the command-line arguments into the prompt, or fall back to the
/// default prompt when none is given.
fn collect_prompt_arg() -> String {
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if prompt.trim().is_empty() {
        DEFAULT_PROMPT.to_string()
    } else {
        prompt
    }
}

/// Stream one answer, printing every delta to stdout as it arrives.
async fn stream_answer(config: ProviderConfig, prompt: &str) -> Result<(), String> {
    let openai_config = OpenAIConfig::new()
        .with_api_key(config.api_key)
        .with_api_base(config.base_url)
        .with_header(SESSION_HEADER, build_session_id())
        .map_err(format_provider_error)?;
    let client = Client::with_config(openai_config);
    let request = build_request(&config.model, prompt)?;
    let mut chunks = client
        .chat()
        .create_stream(request)
        .await
        .map_err(format_provider_error)?;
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
                print!("{text}");
                let _ = std::io::stdout().flush();
            }
            Err(err) => return Err(format_provider_error(err)),
        }
    }
    Ok(())
}

/// Assemble the chat completion request for the prompt.
fn build_request(model: &str, prompt: &str) -> Result<CreateChatCompletionRequest, String> {
    CreateChatCompletionRequestArgs::default()
        .model(model)
        .messages([
            ChatCompletionRequestSystemMessageArgs::default()
                .content("You are a helpful assistant.")
                .build()
                .map_err(format_provider_error)?
                .into(),
            ChatCompletionRequestUserMessageArgs::default()
                .content(prompt)
                .build()
                .map_err(format_provider_error)?
                .into(),
        ])
        .stream(true)
        .build()
        .map_err(format_provider_error)
}

/// Format a provider failure for stderr, truncated to [`MAX_ERROR_CHARS`].
/// The API key is never part of the message.
fn format_provider_error(err: impl Display) -> String {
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

// The keys.env loader below is a self-contained copy of the one in
// rust/tui/examples/streaming/main.rs: examples cannot share code without a
// shared crate, and this binary is meant to stay standalone.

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
