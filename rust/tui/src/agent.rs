//! Typed tool calls and the Rig stepping driver that intercepts them.
//!
//! A [`ToolCall`] is a harness operation the model asks to perform (add a
//! deck, add a card) rather than text to display. [`RigDriver`] steps a Rig
//! `AgentRun` against the provider and pauses at each tool call, returning
//! it typed as a [`PendingToolCall`]; executing it (in SQL, via `srs_db`)
//! is the caller's decision, answered via
//! [`RigDriver::provide_tool_results`].

use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context};
use futures::StreamExt;
use serde::{Deserialize, Serialize};

/// A harness operation requested by the model.
///
/// Serializ­es in externally-tagged form — `{"add_deck":{...}}` /
/// `{"add_card":{...}}` — the text format a model can emit inline, and
/// deserializes back from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ToolCall {
    /// Create a new deck.
    #[serde(rename = "add_deck")]
    AddDeck(AddDeckArgs),
    /// Add a card to an existing deck.
    #[serde(rename = "add_card")]
    AddCard(AddCardArgs),
    /// Replace the tags of an existing card (matched by deck + front).
    #[serde(rename = "set_card_tags")]
    SetCardTags(SetCardTagsArgs),
    /// Update an existing deck's description (matched by name).
    #[serde(rename = "update_deck_description")]
    UpdateDeckDescription(UpdateDeckDescriptionArgs),
}

/// One dynamic tag assignment: a `key` (tag axis, e.g. `part_of_speech`)
/// and one `value` under it. A card may carry several values per key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TagValue {
    pub key: String,
    pub value: String,
}

/// Arguments for [`ToolCall::AddDeck`]: `name` is the new deck's title and
/// `description` describes what the deck is for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddDeckArgs {
    pub name: String,
    pub description: String,
}

/// Arguments for [`ToolCall::AddCard`]: `deck_name` identifies the existing
/// deck receiving the card, `front`/`back` are the card's two sides, and
/// `tags` are dynamic (key, value) assignments applied at creation.
/// `tags` defaults empty so older call JSON without it still parses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddCardArgs {
    pub deck_name: String,
    pub front: String,
    pub back: String,
    #[serde(default)]
    pub tags: Vec<TagValue>,
}

/// Arguments for [`ToolCall::UpdateDeckDescription`]: `deck_name` identifies
/// the deck, `description` replaces its description text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UpdateDeckDescriptionArgs {
    pub deck_name: String,
    pub description: String,
}

/// Arguments for [`ToolCall::SetCardTags`]: `deck_name` + `front` identify
/// the card, `tags` replace its values per key mentioned.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetCardTagsArgs {
    pub deck_name: String,
    pub front: String,
    pub tags: Vec<TagValue>,
}

impl ToolCall {
    /// The provider function name for this call: `"add_deck"`,
    /// `"add_card"`, or `"set_card_tags"`.
    pub fn name(&self) -> &'static str {
        match self {
            ToolCall::AddDeck(_) => "add_deck",
            ToolCall::AddCard(_) => "add_card",
            ToolCall::SetCardTags(_) => "set_card_tags",
            ToolCall::UpdateDeckDescription(_) => "update_deck_description",
        }
    }

    /// The JSON `arguments` string for this call, as sent to the provider.
    pub fn arguments_json(&self) -> String {
        match self {
            ToolCall::AddDeck(args) => {
                serde_json::to_string(args).expect("add_deck args always serialize")
            }
            ToolCall::AddCard(args) => {
                serde_json::to_string(args).expect("add_card args always serialize")
            }
            ToolCall::SetCardTags(args) => {
                serde_json::to_string(args).expect("set_card_tags args always serialize")
            }
            ToolCall::UpdateDeckDescription(args) => {
                serde_json::to_string(args).expect("update_deck_description args always serialize")
            }
        }
    }
}

/// One choice in the tool-approval dialogue: approve the proposed call as
/// is, reject it, or edit its arguments before running it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProposalChoice {
    Yes,
    No,
    Modify,
}

impl ProposalChoice {
    /// The next choice in the cycle `Yes -> No -> Modify -> Yes`.
    pub fn move_next(self) -> Self {
        match self {
            ProposalChoice::Yes => ProposalChoice::No,
            ProposalChoice::No => ProposalChoice::Modify,
            ProposalChoice::Modify => ProposalChoice::Yes,
        }
    }

    /// The previous choice in the cycle `Yes -> No -> Modify -> Yes`.
    pub fn move_prev(self) -> Self {
        match self {
            ProposalChoice::Yes => ProposalChoice::Modify,
            ProposalChoice::No => ProposalChoice::Yes,
            ProposalChoice::Modify => ProposalChoice::No,
        }
    }
}

/// One choice in the post-action dialogue shown after an approved tool
/// call runs: quietly resume reviewing, or have the agent suggest
/// another card/action in a follow-up turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PostActionChoice {
    ContinueReview,
    SuggestAnother,
}

impl PostActionChoice {
    /// The next choice in the cycle `ContinueReview -> SuggestAnother`.
    pub fn move_next(self) -> Self {
        match self {
            PostActionChoice::ContinueReview => PostActionChoice::SuggestAnother,
            PostActionChoice::SuggestAnother => PostActionChoice::ContinueReview,
        }
    }

    /// The previous choice in the cycle `ContinueReview -> SuggestAnother`.
    pub fn move_prev(self) -> Self {
        self.move_next()
    }
}

/// The state of one proposed [`ToolCall`] in the approval dialogue:
/// awaiting the user's choice, or resolved by approval, rejection, an
/// edit-then-approve, or a failed execution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ProposalOutcome {
    Pending { selection: ProposalChoice },
    Approved { summary: String },
    Rejected,
    Modified { summary: String },
    Failed { summary: String },
}

/// Parse a native provider function call (`name` + JSON `arguments` string)
/// into a typed [`ToolCall`].
///
/// An unknown `name`, malformed JSON, or a missing/wrong-typed field is an
/// error carrying the tool name as context; this never panics.
pub fn parse_function_call(name: &str, arguments: &str) -> anyhow::Result<ToolCall> {
    match name {
        "add_deck" => Ok(ToolCall::AddDeck(
            serde_json::from_str(arguments)
                .with_context(|| format!("invalid arguments for tool call '{name}'"))?,
        )),
        "add_card" => Ok(ToolCall::AddCard(
            serde_json::from_str(arguments)
                .with_context(|| format!("invalid arguments for tool call '{name}'"))?,
        )),
        "set_card_tags" => Ok(ToolCall::SetCardTags(
            serde_json::from_str(arguments)
                .with_context(|| format!("invalid arguments for tool call '{name}'"))?,
        )),
        "update_deck_description" => Ok(ToolCall::UpdateDeckDescription(
            serde_json::from_str(arguments)
                .with_context(|| format!("invalid arguments for tool call '{name}'"))?,
        )),
        other => Err(anyhow!("unknown tool call: '{other}'")),
    }
}

/// The OpenAI `tools` payload for every [`ToolCall`] variant, as strict JSON
/// Schema definitions matching the argument structs' fields: every field is
/// a required string and `additionalProperties` is `false`.
pub fn tool_definitions() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "add_deck",
                "description": "Add a new deck. Call this when the user asks to create a new deck.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": { "type": "string", "description": "The new deck's title." },
                        "description": { "type": "string", "description": "What the new deck is for." }
                    },
                    "required": ["name", "description"],
                    "additionalProperties": false
                },
                "strict": true
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "add_card",
                "description": "Add a new flashcard to an existing deck. Call this when the user asks to add a card to a deck.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "deck_name": { "type": "string", "description": "Name of the existing deck receiving the card." },
                        "front": { "type": "string", "description": "The front of the card: the question or prompt." },
                        "back": { "type": "string", "description": "The back of the card: the answer." },
                        "tags": {
                            "type": "array",
                            "description": "Dynamic tag assignments for the card (may be empty). Each item is one (key, value) pair, e.g. tag axis \"part_of_speech\" with value \"noun\".",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "key": { "type": "string", "description": "Tag axis name, e.g. part_of_speech or usage." },
                                    "value": { "type": "string", "description": "Tag value under that key, e.g. noun or informal." }
                                },
                                "required": ["key", "value"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["deck_name", "front", "back", "tags"],
                    "additionalProperties": false
                },
                "strict": true
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "set_card_tags",
                "description": "Replace tags on an existing card. Call this when the user asks to tag, retag, or untag a card. Tags are complete replacement values per key mentioned.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "deck_name": { "type": "string", "description": "Name of the deck containing the card." },
                        "front": { "type": "string", "description": "The front of the existing card to retag." },
                        "tags": {
                            "type": "array",
                            "description": "Replacement tag assignments for the card; each key's values are replaced by the values sent for that key.",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "key": { "type": "string", "description": "Tag axis name, e.g. part_of_speech or usage." },
                                    "value": { "type": "string", "description": "Tag value under that key, e.g. noun or informal." }
                                },
                                "required": ["key", "value"],
                                "additionalProperties": false
                            }
                        }
                    },
                    "required": ["deck_name", "front", "tags"],
                    "additionalProperties": false
                },
                "strict": true
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": "update_deck_description",
                "description": "Update the description of an existing deck. Call this when the user asks to change what a deck is about.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "deck_name": { "type": "string", "description": "Name of the existing deck to update." },
                        "description": { "type": "string", "description": "The deck's new description." }
                    },
                    "required": ["deck_name", "description"],
                    "additionalProperties": false
                },
                "strict": true
            }
        }),
    ]
}

/// Resolve the agent trace log path: `env_value` wins when set and
/// non-empty (used as-is, relative paths included); otherwise the
/// default `aathify-agent-trace.jsonl` inside `temp_dir`.
fn resolve_trace_path(env_value: Option<String>, temp_dir: &Path) -> PathBuf {
    match env_value {
        Some(value) if !value.trim().is_empty() => PathBuf::from(value),
        _ => temp_dir.join("aathify-agent-trace.jsonl"),
    }
}

/// Where agent trace lines are appended: `$AATHIFY_AGENT_LOG` when set,
/// else `aathify-agent-trace.jsonl` in the system temp directory.
pub fn trace_log_path() -> PathBuf {
    resolve_trace_path(
        std::env::var("AATHIFY_AGENT_LOG").ok(),
        &std::env::temp_dir(),
    )
}

/// Append one JSON trace line for a provider turn. Logging must never
/// fail a turn: every IO/serialization error is silently ignored, and
/// only the event payloads built by [`RigDriver`] (request messages,
/// outcome text) are ever written — never client config, headers,
/// api key, or session id.
fn log_trace(event: &serde_json::Value) {
    let Ok(mut line) = serde_json::to_string(event) else {
        return;
    };
    line.push('\n');
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(trace_log_path())
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// One tool call emitted by the model in a turn, with the provider's
/// correlation `id` (needed to answer it with a tool result; empty when
/// the call carried no id). The sole id allowed in sent content — the
/// chat-completions protocol requires it to correlate results.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingToolCall {
    pub id: String,
    pub call: ToolCall,
}

/// Header the Go inference base requires on every request; the
/// balance-billed base ignores it.
const SESSION_HEADER: &str = "x-opencode-session";

/// Provider settings for one agent turn: where to talk, with which key, and
/// which model. Deliberately not `Debug`: the key must never be printed.
pub struct ProviderConfig {
    pub api_key: String,
    pub base_url: String,
    pub model: String,
    /// Per-config session id sent in [`SESSION_HEADER`], generated once when
    /// the config is built so every request from it routes as one session.
    session_id: String,
}

impl ProviderConfig {
    /// Read the provider settings from the environment: `OPENCODE_API_KEY`
    /// is required (set in the environment or a `keys.env` file — see
    /// [`load_keys_env`]); `OPENCODE_BASE_URL` defaults to the Go inference
    /// base and `OPENCODE_MODEL` to `glm-5.3`.
    pub fn from_env() -> Result<Self, String> {
        let api_key = std::env::var("OPENCODE_API_KEY").unwrap_or_default();
        if api_key.trim().is_empty() {
            return Err(String::from(
                "OPENCODE_API_KEY is not set (env or keys.env)",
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
            session_id: build_session_id(),
        })
    }
}

/// Build the per-config value for [`SESSION_HEADER`]: the gateway accepts
/// any stable string and uses it to route a session's requests efficiently.
fn build_session_id() -> String {
    format!("srs-tui-{}", std::process::id())
}

/// Rig message type, re-exported so callers can carry [`RigDriver`] history
/// across runs without naming the `rig` crate themselves.
pub type RigMessage = rig::completion::Message;

/// Session-header envelope for Rig's OpenAI dialect hooks: stamps
/// [`SESSION_HEADER`] from the config's `account_id` field, which this
/// codebase uses solely as the (non-secret, gateway-routable) carrier for
/// the per-config session id. The hook is a plain `fn` pointer because
/// [`DialectHooks`](rig::providers::openai::wire::DialectHooks) stores one.
fn add_session_header(
    config: &rig::providers::openai::wire::OpenAIConfig,
    _request: &rig::completion::CompletionRequest,
    builder: http::request::Builder,
) -> http::request::Builder {
    match &config.account_id {
        Some(session_id) => builder.header(SESSION_HEADER, session_id.as_str()),
        None => builder,
    }
}

/// Hooks stamping [`SESSION_HEADER`] on every completion request.
static SESSION_HOOKS: rig::providers::openai::wire::DialectHooks =
    rig::providers::openai::wire::DialectHooks {
        default_endpoint: None,
        model_route: None,
        completion_envelope: Some(add_session_header),
        modality_envelope: None,
    };

/// The OpenAI-shaped dialect for the Go inference base: stock OpenAI chat
/// quirks plus the session-header hook above.
fn session_dialect() -> rig::providers::openai::wire::Dialect {
    let mut quirks = rig::providers::openai::wire::Quirks::openai();
    quirks.hooks = Some(&SESSION_HOOKS);
    rig::providers::openai::wire::Dialect {
        name: "srs-tui-go",
        base_url: "https://opencode.ai/inference/go/openai/v1",
        api_key_env: "OPENCODE_API_KEY",
        base_url_env: None,
        request_id_header: None,
        alternate_auth: None,
        quirks,
    }
}

/// Build the Rig chat model for this config on the shared reqwest transport,
/// pointed at this config's base URL with its session id carried in
/// `account_id` for [`add_session_header`].
fn build_rig_model(config: &ProviderConfig) -> rig::Model<rig::providers::openai::wire::Chat> {
    let dialect = session_dialect();
    let mut rig_config =
        rig::providers::openai::wire::OpenAIConfig::with_key(&dialect, config.api_key.clone())
            .with_base_url(config.base_url.clone());
    rig_config.account_id = Some(config.session_id.clone());
    rig_config.client().chat(config.model.clone())
}

/// Convert [`tool_definitions`] into Rig tool definitions for advertisement.
fn build_rig_tools() -> anyhow::Result<Vec<rig::completion::ToolDefinition>> {
    tool_definitions()
        .into_iter()
        .map(|definition| {
            let function = &definition["function"];
            let name = function["name"]
                .as_str()
                .ok_or_else(|| anyhow!("tool definition is missing a name"))?;
            let description = function["description"]
                .as_str()
                .ok_or_else(|| anyhow!("tool definition '{name}' is missing a description"))?;
            let parameters = function["parameters"].clone();
            let name = rig::message::ToolName::new(name)
                .map_err(|err| anyhow!("invalid tool name '{name}': {err}"))?;
            Ok(rig::completion::ToolDefinition::new(
                name,
                description.to_string(),
                parameters,
            ))
        })
        .collect()
}

/// Convert Rig's pending calls into this crate's typed [`PendingToolCall`]s,
/// in emission order. Argument maps serialize back to the JSON object string
/// the model sent; a call naming an unknown tool or malformed arguments is
/// an error (the run already rejected calls outside the advertised set, so
/// this only fires on a driver/run desync).
fn convert_rig_pending_calls(
    calls: &[rig::run::PendingToolCall],
) -> anyhow::Result<Vec<PendingToolCall>> {
    calls
        .iter()
        .map(|pending| {
            let tool_call = &pending.tool_call;
            let arguments = serde_json::to_string(&tool_call.function.arguments_value())
                .context("tool call arguments always serialize")?;
            let parsed = parse_function_call(tool_call.function.name.as_str(), &arguments)
                .with_context(|| {
                    format!(
                        "failed to parse tool call '{}' (id: {})",
                        tool_call.function.name, tool_call.id
                    )
                })?;
            Ok(PendingToolCall {
                id: tool_call.id.wire().into_owned(),
                call: parsed,
            })
        })
        .collect()
}

/// Incremental-text gate for one Rig streamed turn: text fragments before
/// the first tool-call part are kept (and forwarded); anything arriving
/// after a tool-call part started is truncated.
#[derive(Default)]
struct RigTextGate {
    text: String,
    seen_tool_call: bool,
}

impl RigTextGate {
    /// Append a text fragment unless a tool call was already seen. Returns
    /// the fragment when kept, `None` when truncated.
    fn push_text<'a>(&mut self, delta: &'a str) -> Option<&'a str> {
        if self.seen_tool_call {
            return None;
        }
        self.text.push_str(delta);
        Some(delta)
    }

    /// Mark that a tool-call part started, truncating later text.
    fn mark_tool_call(&mut self) {
        self.seen_tool_call = true;
    }
}

/// One event from [`RigDriver::next_event`].
#[derive(Debug, Clone, PartialEq)]
pub enum DriverEvent {
    /// One incremental text fragment, streamed before any tool call in the
    /// current model turn (text after a tool-call part started is truncated,
    /// per the pre-tool-call-text invariant).
    Text(String),
    /// The model emitted tool calls; the driver is paused before execution
    /// until [`RigDriver::provide_tool_results`] answers every call.
    ToolCalls(Vec<PendingToolCall>),
    /// The run finished: final assistant `text`, plus the full message
    /// `history` (input history included) for multi-turn carry-over into a
    /// new driver's [`RigDriver::new`].
    Done {
        history: Vec<RigMessage>,
        text: String,
    },
}

/// One in-flight Rig model stream and the per-turn bookkeeping it needs.
struct RigStreamingState {
    stream: rig::streaming::Streamed<rig::operation::Completion>,
    prepared: rig::run::PreparedRequest,
    gate: RigTextGate,
}

/// Internal stepping state of a [`RigDriver`].
enum RigDriverState {
    /// Ready to ask the run for its next step.
    Ready,
    /// A model stream is in flight for the current turn (boxed: the stream
    /// plus prepared request dwarf the other variants).
    Streaming(Box<RigStreamingState>),
    /// Paused at a `CallTools` step until tool results are provided.
    AwaitingToolResults {
        pending: Vec<rig::run::PendingToolCall>,
    },
    /// Terminal.
    Done,
}

/// Driver stepping a Rig `AgentRun` against the configured provider,
/// pausing at tool calls so a UI (or a test harness) decides execution.
/// One driver instance is one whole user turn, including every tool
/// round-trip and follow-up round inside the run.
pub struct RigDriver {
    run: rig::run::AgentRun,
    model: rig::Model<rig::providers::openai::wire::Chat>,
    system: String,
    state: RigDriverState,
}

impl RigDriver {
    /// Build a driver for one user prompt over `history` (Rig messages from
    /// a previous run's [`DriverEvent::Done`] history, or empty), with
    /// `system` as the preamble on every model call. The model-call budget
    /// is 32, spanning the initial turn plus several tool/suggest rounds
    /// inside the one run.
    pub fn new(
        config: &ProviderConfig,
        system: impl Into<String>,
        history: Vec<RigMessage>,
        user_prompt: impl Into<String>,
    ) -> Self {
        let run = rig::run::AgentRun::new(RigMessage::user(user_prompt.into()))
            .with_history(history)
            .max_turns(32);
        Self {
            run,
            model: build_rig_model(config),
            system: system.into(),
            state: RigDriverState::Ready,
        }
    }

    /// The full message history so far, via the run's `full_history()`.
    pub fn history(&self) -> Vec<RigMessage> {
        self.run.full_history()
    }

    /// Advance until the next UI-visible boundary: one text fragment,
    /// a paused tool-call batch, or run completion. Streams the current
    /// model reply incrementally; a tool-call part truncates later text in
    /// that turn and pauses the driver at [`DriverEvent::ToolCalls`] once
    /// the turn's reply is folded into the run.
    pub async fn next_event(&mut self) -> anyhow::Result<DriverEvent> {
        loop {
            match std::mem::replace(&mut self.state, RigDriverState::Ready) {
                RigDriverState::Done => {
                    self.state = RigDriverState::Done;
                    return Err(anyhow!("rig driver already finished"));
                }
                RigDriverState::AwaitingToolResults { pending } => {
                    self.state = RigDriverState::AwaitingToolResults { pending };
                    return Err(anyhow!(
                        "rig driver is paused at tool calls; call provide_tool_results first"
                    ));
                }
                RigDriverState::Streaming(boxed) => {
                    let RigStreamingState {
                        mut stream,
                        prepared,
                        mut gate,
                    } = *boxed;
                    match stream.next().await {
                        Some(Ok(item)) => {
                            let event = match &item {
                                rig::streaming::Item::Event(
                                    rig::streaming::StreamEvent::Text { text, .. },
                                ) => gate.push_text(text).map(ToOwned::to_owned),
                                rig::streaming::Item::Event(
                                    rig::streaming::StreamEvent::Start {
                                        kind: rig::streaming::PartKind::ToolCall,
                                        ..
                                    },
                                )
                                | rig::streaming::Item::Event(
                                    rig::streaming::StreamEvent::Arguments { .. },
                                )
                                | rig::streaming::Item::Event(rig::streaming::StreamEvent::End {
                                    content: rig::message::AssistantContent::ToolCall(_),
                                    ..
                                }) => {
                                    gate.mark_tool_call();
                                    None
                                }
                                _ => None,
                            };
                            self.state = RigDriverState::Streaming(Box::new(RigStreamingState {
                                stream,
                                prepared,
                                gate,
                            }));
                            match event {
                                Some(text) => return Ok(DriverEvent::Text(text)),
                                None => continue,
                            }
                        }
                        Some(Err(err)) => {
                            self.state = RigDriverState::Done;
                            return Err(anyhow!("provider stream failed: {err}"));
                        }
                        None => {
                            let response = stream.finish().await.map_err(|err| {
                                anyhow!("provider stream failed to finish: {err}")
                            })?;
                            let outcome = self
                                .run
                                .model_response(rig::run::ModelTurn::from_response(
                                    &response, &prepared,
                                ))
                                .map_err(|err| anyhow!("rig run rejected the model turn: {err}"))?;
                            match outcome {
                                rig::run::ModelTurnOutcome::Continue { .. }
                                | rig::run::ModelTurnOutcome::TurnRetried => continue,
                                rig::run::ModelTurnOutcome::NeedsResolution(context) => {
                                    self.state = RigDriverState::Done;
                                    return Err(anyhow!(
                                    "model emitted a tool call outside the advertised set: {context:?}"
                                ));
                                }
                            }
                        }
                    }
                }
                RigDriverState::Ready => {
                    match self
                        .run
                        .next_step()
                        .map_err(|err| anyhow!("rig run failed: {err}"))?
                    {
                        rig::run::AgentRunStep::CallModel {
                            prompt,
                            history,
                            turn,
                        } => {
                            let tools = build_rig_tools()?;
                            self.run.advertise_tools(turn, tools.clone());
                            let mut spec = rig::run::RunSpec::new();
                            spec.preamble = Some(self.system.clone());
                            let capabilities = self.model.capabilities().completion;
                            let prepared = rig::run::prepare_request(
                                &spec,
                                &capabilities,
                                &history,
                                tools,
                                None,
                                None,
                            )
                            .map_err(|err| anyhow!("failed to prepare rig request: {err}"))?;
                            let request = prepared
                                .clone()
                                .apply(rig::completion::CompletionRequest::new(prompt));
                            log_trace(&serde_json::json!({
                                "event": "rig_request",
                                "turn": turn,
                                "messages": serde_json::to_value(&request.chat_history).unwrap_or(serde_json::Value::Null),
                            }));
                            let stream = self
                                .model
                                .stream(request)
                                .map_err(|err| anyhow!("provider failed to start stream: {err}"))?;
                            self.state = RigDriverState::Streaming(Box::new(RigStreamingState {
                                stream,
                                prepared,
                                gate: RigTextGate::default(),
                            }));
                            continue;
                        }
                        rig::run::AgentRunStep::CallTools { calls } => {
                            let converted = convert_rig_pending_calls(&calls)?;
                            self.state = RigDriverState::AwaitingToolResults { pending: calls };
                            return Ok(DriverEvent::ToolCalls(converted));
                        }
                        rig::run::AgentRunStep::Done(response) => {
                            self.state = RigDriverState::Done;
                            let text = response.output();
                            log_trace(&serde_json::json!({
                                "event": "rig_outcome",
                                "text": text,
                            }));
                            return Ok(DriverEvent::Done {
                                history: self.run.full_history(),
                                text,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Answer the paused tool-call batch with `(call id, result text)` pairs
    /// in call order, feeding [`AgentRun::tool_results`](rig::run::AgentRun::tool_results).
    /// Each pair is matched against the paused calls by wire id (a call the
    /// provider sent without an id is answered by its rig-issued wire id);
    /// a result for a pre-resolved call returns the run's own synthetic
    /// content instead of the caller's text. Every paused call must be
    /// answered exactly once or the run rejects the batch.
    pub fn provide_tool_results(&mut self, results: Vec<(String, String)>) -> anyhow::Result<()> {
        let RigDriverState::AwaitingToolResults { pending } = &self.state else {
            return Err(anyhow!(
                "provide_tool_results called while no tool calls are pending"
            ));
        };
        let mut contents = Vec::with_capacity(results.len());
        for (id, text) in &results {
            let pending_call = pending
                .iter()
                .find(|pending| pending.tool_call.id.wire() == id.as_str())
                .ok_or_else(|| anyhow!("tool result for unknown or duplicate call id '{id}'"))?;
            contents.push(pending_call.preresolved_result.clone().unwrap_or_else(|| {
                rig::message::UserContent::ToolResult(
                    pending_call
                        .tool_call
                        .result(vec![rig::message::ToolResultContent::text(text.clone())]),
                )
            }));
        }
        self.run
            .tool_results(contents)
            .map_err(|err| anyhow!("rig run rejected tool results: {err}"))?;
        self.state = RigDriverState::Ready;
        Ok(())
    }
}

/// Load `keys.env` from the working directory or its ancestors into the
/// environment, without overriding keys that are already set. Missing file
/// or read failures are silently ignored: the environment simply stays
/// as-is.
pub fn load_keys_env() {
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

/// Parse KEY=VALUE lines from a `keys.env` file: blank lines and `#`
/// comments are skipped, surrounding whitespace is trimmed, and matching
/// quotes around the value are stripped. Lines without `=` are ignored.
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

#[cfg(test)]
mod tests {
    use super::*;

    fn add_deck() -> ToolCall {
        ToolCall::AddDeck(AddDeckArgs {
            name: String::from("Fruits"),
            description: String::from("Fruit vocabulary"),
        })
    }

    fn add_card() -> ToolCall {
        ToolCall::AddCard(AddCardArgs {
            deck_name: String::from("Fruits"),
            front: String::from("apple"),
            back: String::from("a round fruit"),
            tags: vec![TagValue {
                key: String::from("part_of_speech"),
                value: String::from("noun"),
            }],
        })
    }

    #[test]
    fn serializes_add_deck_externally_tagged() {
        let json = serde_json::to_string(&add_deck()).expect("serialize add_deck");
        assert_eq!(
            json,
            r#"{"add_deck":{"name":"Fruits","description":"Fruit vocabulary"}}"#
        );
    }

    #[test]
    fn serializes_add_card_externally_tagged() {
        let json = serde_json::to_string(&add_card()).expect("serialize add_card");
        assert_eq!(
            json,
            r#"{"add_card":{"deck_name":"Fruits","front":"apple","back":"a round fruit","tags":[{"key":"part_of_speech","value":"noun"}]}}"#
        );
    }

    #[test]
    fn round_trips_both_variants() {
        for call in [add_deck(), add_card()] {
            let json = serde_json::to_string(&call).expect("serialize tool call");
            let parsed: ToolCall = serde_json::from_str(&json).expect("deserialize tool call");
            assert_eq!(parsed, call);
        }
    }

    #[test]
    fn deserializes_text_format() {
        let deck: ToolCall = serde_json::from_str(
            r#"{"add_deck":{"name":"Fruits","description":"Fruit vocabulary"}}"#,
        )
        .expect("deserialize add_deck text");
        assert_eq!(deck, add_deck());
        let card: ToolCall = serde_json::from_str(
            r#"{"add_card":{"deck_name":"Fruits","front":"apple","back":"a round fruit","tags":[{"key":"part_of_speech","value":"noun"}]}}"#,
        )
        .expect("deserialize add_card text");
        assert_eq!(card, add_card());
    }

    #[test]
    fn add_card_without_tags_field_defaults_empty_and_set_card_tags_parses() {
        let parsed = parse_function_call(
            "add_card",
            r#"{"deck_name":"Fruits","front":"apple","back":"a round fruit"}"#,
        )
        .expect("old JSON without tags parses");
        match parsed {
            ToolCall::AddCard(args) => assert!(args.tags.is_empty()),
            other => panic!("expected add_card, got {other:?}"),
        }
        let parsed = parse_function_call(
            "set_card_tags",
            r#"{"deck_name":"Fruits","front":"apple","tags":[{"key":"usage","value":"informal"}]}"#,
        )
        .expect("set_card_tags parses");
        assert_eq!(parsed.name(), "set_card_tags");
        match parsed {
            ToolCall::SetCardTags(args) => {
                assert_eq!(args.tags.len(), 1);
                assert_eq!(args.tags[0].key, "usage");
            }
            other => panic!("expected set_card_tags, got {other:?}"),
        }
    }

    #[test]
    fn name_matches_variant() {
        assert_eq!(add_deck().name(), "add_deck");
        assert_eq!(add_card().name(), "add_card");
    }

    #[test]
    fn parse_function_call_succeeds_for_both_tools() {
        let deck = parse_function_call(
            "add_deck",
            r#"{"name":"Fruits","description":"Fruit vocabulary"}"#,
        )
        .expect("parse add_deck call");
        assert_eq!(deck, add_deck());
        let card = parse_function_call(
            "add_card",
            r#"{"deck_name":"Fruits","front":"apple","back":"a round fruit","tags":[{"key":"part_of_speech","value":"noun"}]}"#,
        )
        .expect("parse add_card call");
        assert_eq!(card, add_card());
    }

    #[test]
    fn parse_function_call_rejects_unknown_name() {
        let err = parse_function_call("delete_deck", "{}").expect_err("unknown tool must fail");
        assert!(
            format!("{err:#}").contains("unknown tool call: 'delete_deck'"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn parse_function_call_rejects_malformed_json() {
        let err = parse_function_call("add_deck", "{not json").expect_err("bad JSON must fail");
        assert!(
            format!("{err:#}").contains("invalid arguments for tool call 'add_deck'"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn parse_function_call_rejects_missing_field() {
        let err = parse_function_call("add_card", r#"{"deck_name":"Fruits","front":"apple"}"#)
            .expect_err("missing field must fail");
        assert!(
            format!("{err:#}").contains("invalid arguments for tool call 'add_card'"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn tool_definitions_match_structs() {
        let definitions = tool_definitions();
        let names: Vec<&str> = definitions
            .iter()
            .map(|definition| {
                definition["function"]["name"]
                    .as_str()
                    .expect("tool definition has a name")
            })
            .collect();
        assert_eq!(
            names,
            [
                "add_deck",
                "add_card",
                "set_card_tags",
                "update_deck_description"
            ]
        );

        let expected: [(&str, &[&str]); 4] = [
            ("add_deck", &["name", "description"]),
            ("add_card", &["deck_name", "front", "back", "tags"]),
            ("set_card_tags", &["deck_name", "front", "tags"]),
            ("update_deck_description", &["deck_name", "description"]),
        ];
        for (name, fields) in expected {
            let definition = definitions
                .iter()
                .find(|definition| definition["function"]["name"] == name)
                .expect("tool definition present");
            assert_eq!(definition["type"], "function");
            let function = &definition["function"];
            assert_eq!(function["strict"], true);
            let parameters = &function["parameters"];
            assert_eq!(parameters["type"], "object");
            assert_eq!(parameters["additionalProperties"], false);
            let required: Vec<&str> = parameters["required"]
                .as_array()
                .expect("required is an array")
                .iter()
                .map(|field| field.as_str().expect("required field is a string"))
                .collect();
            assert_eq!(required, fields);
            let properties = parameters["properties"]
                .as_object()
                .expect("properties is an object");
            let mut property_names: Vec<&str> = properties.keys().map(String::as_str).collect();
            property_names.sort_unstable();
            let mut sorted_fields: Vec<&str> = fields.to_vec();
            sorted_fields.sort_unstable();
            assert_eq!(property_names, sorted_fields);
            for field in fields {
                let property = properties.get(*field).expect("property present");
                if *field == "tags" {
                    assert_eq!(property["type"], "array");
                    let items = &property["items"];
                    assert_eq!(items["type"], "object");
                    assert_eq!(items["additionalProperties"], false);
                    let item_required: Vec<&str> = items["required"]
                        .as_array()
                        .expect("item required is an array")
                        .iter()
                        .map(|field| field.as_str().expect("required field is a string"))
                        .collect();
                    assert_eq!(item_required, ["key", "value"]);
                } else {
                    assert_eq!(property["type"], "string");
                }
            }
        }
    }

    #[test]
    fn post_action_choice_cycles_continue_suggest() {
        assert_eq!(
            PostActionChoice::ContinueReview.move_next(),
            PostActionChoice::SuggestAnother
        );
        assert_eq!(
            PostActionChoice::SuggestAnother.move_next(),
            PostActionChoice::ContinueReview
        );
        assert_eq!(
            PostActionChoice::ContinueReview.move_prev(),
            PostActionChoice::SuggestAnother
        );
        assert_eq!(
            PostActionChoice::SuggestAnother.move_prev(),
            PostActionChoice::ContinueReview
        );
    }

    #[test]
    fn proposal_choice_cycles_yes_no_modify() {
        assert_eq!(ProposalChoice::Yes.move_next(), ProposalChoice::No);
        assert_eq!(ProposalChoice::No.move_next(), ProposalChoice::Modify);
        assert_eq!(ProposalChoice::Modify.move_next(), ProposalChoice::Yes);
        assert_eq!(ProposalChoice::Yes.move_prev(), ProposalChoice::Modify);
        assert_eq!(ProposalChoice::Modify.move_prev(), ProposalChoice::No);
        assert_eq!(ProposalChoice::No.move_prev(), ProposalChoice::Yes);
    }

    #[test]
    fn trace_path_env_wins_and_empty_falls_back_to_temp() {
        let temp = PathBuf::from("/tmp/some-temp");
        assert_eq!(
            resolve_trace_path(Some("/var/log/trace.jsonl".to_string()), &temp),
            PathBuf::from("/var/log/trace.jsonl")
        );
        assert_eq!(
            resolve_trace_path(Some("relative/trace.jsonl".to_string()), &temp),
            PathBuf::from("relative/trace.jsonl")
        );
        assert_eq!(
            resolve_trace_path(Some(String::new()), &temp),
            temp.join("aathify-agent-trace.jsonl")
        );
        assert_eq!(
            resolve_trace_path(None, &temp),
            temp.join("aathify-agent-trace.jsonl")
        );
    }

    #[test]
    fn rig_text_gate_truncates_text_after_tool_call() {
        let mut gate = RigTextGate::default();
        assert_eq!(gate.push_text("Adding: "), Some("Adding: "));
        assert_eq!(gate.push_text("deck."), Some("deck."));
        gate.mark_tool_call();
        assert_eq!(gate.push_text(" trailing"), None);
        assert_eq!(gate.text, "Adding: deck.");
    }
}
