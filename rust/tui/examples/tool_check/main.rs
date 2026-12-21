//! Standalone Rig tool-call check: prove that a Rig `AgentRun` stepped by
//! [`RigDriver`] pauses at a typed tool call (answered here with a canned
//! result), and that a plain question comes back as text with no tool call.
//! No TUI, no database — the intercepted call is only printed.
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

use std::fmt::Display;
use std::io::Write;

use srs_tui::agent::{
    load_keys_env, DriverEvent, PendingToolCall, ProviderConfig, RigDriver, RigMessage, ToolCall,
};

/// Cap on provider error text printed to stderr, so a verbose failure cannot
/// flood the terminal. Large enough to keep a provider's actionable message
/// intact — e.g. a quota guidance note runs past 300 chars.
const MAX_ERROR_CHARS: usize = 600;

/// Canned result fed back for the add-deck call in the prototype check:
/// no database exists here, so the run is answered in words only.
const CANNED_DECK_RESULT: &str = "Deck 'Fruits' created (prototype)";

/// Which case(s) to run, from the single command-line argument.
enum Case {
    AddDeck,
    NoTool,
    Both,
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
            eprintln!("{message}; tool check unavailable");
            std::process::exit(2);
        }
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    match runtime.block_on(run_cases(&config, &case)) {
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
async fn run_cases(config: &ProviderConfig, case: &Case) -> Result<bool, String> {
    let mut passed = true;
    if matches!(case, Case::AddDeck | Case::Both) {
        passed &= run_add_deck_case(config).await?;
    }
    if matches!(case, Case::NoTool | Case::Both) {
        passed &= run_no_tool_case(config).await?;
    }
    Ok(passed)
}

/// Drive one Rig run to completion, printing streamed text as it arrives,
/// auto-deciding every paused tool-call batch with `answer`, and returning
/// the run's final text, the first batch seen, and the full history.
async fn drive_run(
    mut driver: RigDriver,
    answer: impl Fn(&PendingToolCall) -> String,
) -> Result<(String, Option<Vec<PendingToolCall>>, Vec<RigMessage>), String> {
    let mut first_batch: Option<Vec<PendingToolCall>> = None;
    loop {
        match driver.next_event().await.map_err(format_provider_error)? {
            DriverEvent::Text(text) => {
                print!("{text}");
                std::io::stdout().flush().ok();
            }
            DriverEvent::ToolCalls(calls) => {
                println!("\npaused at tool calls: {calls:?}");
                if first_batch.is_none() {
                    first_batch = Some(calls.clone());
                }
                let results = calls
                    .iter()
                    .map(|call| (call.id.clone(), answer(call)))
                    .collect();
                driver
                    .provide_tool_results(results)
                    .map_err(format_provider_error)?;
            }
            DriverEvent::Done { history, text } => {
                return Ok((text, first_batch, history));
            }
        }
    }
}

/// Add-deck case: the model must pause at an intercepted
/// `AddDeck{name: "Fruits", description: contains "Fruit"}` call, accept the
/// canned result fed back, and finish with text. A follow-up driver seeded
/// with the first run's history must then recall the deck name, proving
/// cross-run history carry-over.
async fn run_add_deck_case(config: &ProviderConfig) -> Result<bool, String> {
    let driver = RigDriver::new(
        config,
        "You have access to deck tools. Call the add_deck tool to add the deck the user describes.",
        Vec::new(),
        "Add a new deck named 'Fruits' with the description 'Fruit vocabulary'. Use the add_deck tool.",
    );
    let (text, first_batch, history) = drive_run(driver, |call| match &call.call {
        ToolCall::AddDeck(_) => CANNED_DECK_RESULT.to_string(),
        ToolCall::AddCard(_) => String::from("Card added (prototype)"),
        ToolCall::SetCardTags(_) => String::from("Tags updated (prototype)"),
        ToolCall::UpdateDeckDescription(_) => String::from("Description updated (prototype)"),
    })
    .await?;
    println!("add-deck final text: {text}");
    println!("add-deck history messages: {}", history.len());
    let call_passed = matches!(
        first_batch.as_deref().and_then(|calls| calls.first()),
        Some(PendingToolCall {
            call: ToolCall::AddDeck(args),
            ..
        }) if args.name == "Fruits" && args.description.contains("Fruit")
    );
    println!("add-deck: {}", if call_passed { "PASS" } else { "FAIL" });

    let follow_up = RigDriver::new(
        config,
        "You are a helpful assistant.",
        history,
        "What deck did I just ask you to add? Reply with just its name. Do not use any tools.",
    );
    let (follow_text, follow_batch, _) =
        drive_run(follow_up, |_| String::from("Done (prototype)")).await?;
    let history_passed = follow_batch.is_none() && follow_text.to_lowercase().contains("fruit");
    println!("history-carry text: {follow_text}");
    println!(
        "history-carry: {}",
        if history_passed { "PASS" } else { "FAIL" }
    );
    Ok(call_passed && history_passed)
}

/// No-tool case: with the same tool definitions advertised, a plain
/// arithmetic question must come back as text with no tool call.
async fn run_no_tool_case(config: &ProviderConfig) -> Result<bool, String> {
    let driver = RigDriver::new(
        config,
        "You are a helpful assistant.",
        Vec::new(),
        "What is 2+2? Reply with just the number. Do not use any tools.",
    );
    let (text, batch, _) = drive_run(driver, |call| match &call.call {
        ToolCall::AddDeck(_) => CANNED_DECK_RESULT.to_string(),
        ToolCall::AddCard(_) => String::from("Card added (prototype)"),
        ToolCall::SetCardTags(_) => String::from("Tags updated (prototype)"),
        ToolCall::UpdateDeckDescription(_) => String::from("Description updated (prototype)"),
    })
    .await?;
    println!("no-tool text: {text}");
    let passed = batch.is_none();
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
