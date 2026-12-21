//! Standalone tool-call check: prove that one streaming turn intercepts a
//! typed tool call, and that a plain question comes back as text with no
//! tool call. No TUI, no database — the intercepted call is only printed.
//!
//! Usage: `cargo run -q -p srs-tui --example tool_check -- [add-deck|no-tool]`
//! (without an argument, both cases run sequentially).
//!
//! The API key comes from `OPENCODE_API_KEY` — set in the environment or in
//! a `keys.env` file in the working directory or its ancestors (loaded once
//! at startup, never overriding an existing environment variable). A missing
//! key exits with code 2; a provider failure or a failed case prints to
//! stderr/stdout and exits with code 1. `OPENCODE_BASE_URL` and
//! `OPENCODE_MODEL` override the endpoint and model (defaults: the Go
//! inference base `https://opencode.ai/inference/go/openai/v1` and
//! `glm-5.3`, a Chat Completions model this key's subscription covers). The
//! key is never printed.

use std::{fmt::Display, path::PathBuf};

use async_openai::{config::OpenAIConfig, Client};
use srs_tui::agent::{run_turn, ToolCall};

/// Cap on provider error text printed to stderr, so a verbose failure cannot
/// flood the terminal. Large enough to keep a provider's actionable message
/// intact — e.g. a quota guidance note runs past 300 chars.
const MAX_ERROR_CHARS: usize = 600;

/// Header the Go inference base requires on every request; the balance-billed
/// base ignores it.
const SESSION_HEADER: &str = "x-opencode-session";

/// Which case(s) to run, from the single command-line argument.
enum Case {
    AddDeck,
    NoTool,
    Both,
}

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
                "OPENCODE_API_KEY is not set (env or keys.env); tool check unavailable",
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
    let case = match collect_case_arg() {
        Ok(case) => case,
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    };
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
    match runtime.block_on(run_cases(config, &case)) {
        Ok(true) => {}
        Ok(false) => std::process::exit(1),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

/// Map the single command-line argument to a case: `add-deck`, `no-tool`, or
/// both when no argument is given.
fn collect_case_arg() -> Result<Case, String> {
    match std::env::args().nth(1).as_deref() {
        None => Ok(Case::Both),
        Some("add-deck") => Ok(Case::AddDeck),
        Some("no-tool") => Ok(Case::NoTool),
        Some(other) => Err(format!(
            "unknown argument '{other}'; usage: tool_check [add-deck|no-tool]"
        )),
    }
}

/// Run the selected case(s) against the provider. Returns whether every
/// selected case passed; a provider failure is an `Err`.
async fn run_cases(config: ProviderConfig, case: &Case) -> Result<bool, String> {
    let openai_config = OpenAIConfig::new()
        .with_api_key(config.api_key)
        .with_api_base(config.base_url)
        .with_header(SESSION_HEADER, build_session_id())
        .map_err(format_provider_error)?;
    let client = Client::with_config(openai_config);

    let mut passed = true;
    if matches!(case, Case::AddDeck | Case::Both) {
        passed &= run_add_deck_case(&client, &config.model).await?;
    }
    if matches!(case, Case::NoTool | Case::Both) {
        passed &= run_no_tool_case(&client, &config.model).await?;
    }
    Ok(passed)
}

/// Add-deck case: the model must answer with an intercepted
/// `AddDeck{name: "Fruits", description: contains "Fruit"}` call.
async fn run_add_deck_case(client: &Client<OpenAIConfig>, model: &str) -> Result<bool, String> {
    let outcome = run_turn(
        client,
        model,
        "You have access to deck tools. Call the add_deck tool to add the deck the user describes.",
        "Add a new deck named 'Fruits' with the description 'Fruit vocabulary'. Use the add_deck tool.",
        &mut |_| {},
    )
    .await
    .map_err(format_provider_error_chain)?;
    println!("add-deck outcome: {outcome:?}");
    let passed = matches!(
        &outcome.tool_call,
        Some(ToolCall::AddDeck(args))
            if args.name == "Fruits" && args.description.contains("Fruit")
    );
    println!("add-deck: {}", if passed { "PASS" } else { "FAIL" });
    Ok(passed)
}

/// No-tool case: with the same tool definitions attached, a plain arithmetic
/// question must come back as text with no tool call.
async fn run_no_tool_case(client: &Client<OpenAIConfig>, model: &str) -> Result<bool, String> {
    let outcome = run_turn(
        client,
        model,
        "You are a helpful assistant.",
        "What is 2+2? Reply with just the number. Do not use any tools.",
        &mut |_| {},
    )
    .await
    .map_err(format_provider_error_chain)?;
    println!("no-tool outcome: {outcome:?}");
    println!("no-tool text: {}", outcome.text);
    let passed = outcome.tool_call.is_none();
    println!("no-tool: {}", if passed { "PASS" } else { "FAIL" });
    Ok(passed)
}

/// Format a provider failure for stderr, truncated to [`MAX_ERROR_CHARS`].
/// The API key is never part of the message.
fn format_provider_error(err: impl Display) -> String {
    format!("Provider error: {err}")
        .chars()
        .take(MAX_ERROR_CHARS)
        .collect()
}

/// Format an `anyhow` provider failure (with its context chain) for stderr,
/// truncated to [`MAX_ERROR_CHARS`].
fn format_provider_error_chain(err: anyhow::Error) -> String {
    format!("Provider error: {err:#}")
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
// rust/tui/examples/provider_check/main.rs: examples cannot share code
// without a shared crate, and this binary is meant to stay standalone.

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
