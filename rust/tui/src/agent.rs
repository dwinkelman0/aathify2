//! Typed tool calls and the prompting turn that intercepts them.
//!
//! A [`ToolCall`] is a harness operation the model asks to perform (add a
//! deck, add a card) rather than text to display. [`run_turn`] streams one
//! provider turn with the tool definitions attached and returns any tool
//! call the model emitted as a typed [`ToolCall`]; executing it (in SQL, via
//! `srs_db`) is a later slice.

use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, Context};
use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionRequestAssistantMessageArgs, ChatCompletionRequestSystemMessageArgs,
        ChatCompletionRequestUserMessageArgs, ChatCompletionTools, CreateChatCompletionRequestArgs,
    },
    Client,
};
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
}

/// Arguments for [`ToolCall::AddDeck`]: `name` is the new deck's title and
/// `description` describes what the deck is for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddDeckArgs {
    pub name: String,
    pub description: String,
}

/// Arguments for [`ToolCall::AddCard`]: `deck_name` identifies the existing
/// deck receiving the card, and `front`/`back` are the card's two sides.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddCardArgs {
    pub deck_name: String,
    pub front: String,
    pub back: String,
}

impl ToolCall {
    /// The provider function name for this call: `"add_deck"` or `"add_card"`.
    pub fn name(&self) -> &'static str {
        match self {
            ToolCall::AddDeck(_) => "add_deck",
            ToolCall::AddCard(_) => "add_card",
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
                        "back": { "type": "string", "description": "The back of the card: the answer." }
                    },
                    "required": ["deck_name", "front", "back"],
                    "additionalProperties": false
                },
                "strict": true
            }
        }),
    ]
}

/// Convert [`tool_definitions`] into the typed tools the request builder
/// takes, verifying each definition deserializes as a function tool.
fn build_chat_tools() -> anyhow::Result<Vec<ChatCompletionTools>> {
    tool_definitions()
        .into_iter()
        .map(|definition| {
            serde_json::from_value(definition).context("tool definition is not a function tool")
        })
        .collect()
}

pub use async_openai::types::chat::ChatCompletionRequestMessage;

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
/// only the event payloads built in `stream_turn` (request messages,
/// outcome text/tool calls, error strings) are ever written — never
/// client config, headers, api key, or session id.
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

/// The result of one [`run_turn`]: the streamed assistant `text`
/// (possibly empty when the model answered with tool calls instead;
/// content emitted after the first tool call is truncated) and every
/// typed entry in `tool_calls`, in emission order.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub text: String,
    pub tool_calls: Vec<PendingToolCall>,
}

/// A streamed tool call being reassembled from its deltas.
struct AccumulatedToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Accumulates one streamed turn: content deltas before the first tool
/// delta are worth keeping (outcome text, forwarded to the sink);
/// anything the model emits after the tool call within the same turn is
/// truncated — neither forwarded nor accumulated — so the outcome text
/// is exactly the pre-tool-call reply.
#[derive(Default)]
struct TurnAccumulator {
    text: String,
    tool_calls: BTreeMap<u32, AccumulatedToolCall>,
    seen_tool_call: bool,
}

impl TurnAccumulator {
    /// Append a content delta unless a tool call was already seen.
    /// Returns the delta when kept (for forwarding to the sink), `None`
    /// when truncated.
    fn push_content<'a>(&mut self, delta: &'a str) -> Option<&'a str> {
        if self.seen_tool_call {
            return None;
        }
        self.text.push_str(delta);
        Some(delta)
    }

    /// Accumulate one tool-call delta fragment at `index`: marks the
    /// tool call as seen (truncating later content), replaces the id
    /// when present, and appends name/arguments fragments.
    fn push_tool_delta(
        &mut self,
        index: u32,
        id: Option<&str>,
        name: Option<&str>,
        arguments: Option<&str>,
    ) {
        self.seen_tool_call = true;
        let accumulated = self
            .tool_calls
            .entry(index)
            .or_insert_with(|| AccumulatedToolCall {
                id: None,
                name: String::new(),
                arguments: String::new(),
            });
        if let Some(id) = id {
            accumulated.id = Some(id.to_string());
        }
        if let Some(name) = name {
            accumulated.name.push_str(name);
        }
        if let Some(arguments) = arguments {
            accumulated.arguments.push_str(arguments);
        }
    }
}

/// Run one streaming chat turn with the tool definitions attached and
/// intercept any tool call the model emits.
///
/// Content deltas accumulate into `text` and are also handed to `sink`, one
/// call per delta; tool-call deltas accumulate by index (id, function name,
/// and the concatenated `arguments` fragments). At stream end, every
/// accumulated call (in index order) is parsed via
/// [`parse_function_call`] and returned as a [`PendingToolCall`] with
/// its accumulated id; a parse failure on any call is an error. Content
/// emitted after the first tool delta is truncated (see
/// `TurnAccumulator`).
pub async fn run_turn(
    client: &Client<OpenAIConfig>,
    model: &str,
    system: &str,
    user: &str,
    sink: &mut dyn FnMut(&str),
) -> anyhow::Result<TurnOutcome> {
    let messages = vec![
        ChatCompletionRequestSystemMessageArgs::default()
            .content(system)
            .build()
            .context("failed to build system message")?
            .into(),
        ChatCompletionRequestUserMessageArgs::default()
            .content(user)
            .build()
            .context("failed to build user message")?
            .into(),
    ];
    run_turn_messages(client, model, messages, sink).await
}

/// Run one streaming turn over a fully-built message list (see
/// [`ConversationState::messages_for_turn`]): content deltas go to
/// `sink` exactly as in [`run_turn`]; a tool call in the reply is again
/// returned typed in the outcome.
pub async fn run_turn_messages(
    client: &Client<OpenAIConfig>,
    model: &str,
    messages: Vec<ChatCompletionRequestMessage>,
    sink: &mut dyn FnMut(&str),
) -> anyhow::Result<TurnOutcome> {
    stream_turn(client, model, messages, sink).await
}

/// Everything ever queued for (or sent to) the provider in one
/// conversation. Chat completions is stateless, so every request resends
/// the full history; `sent_count` tracks which prefix a completed turn
/// has acknowledged, making the still-pending suffix
/// (`history[sent_count..]`, see [`ConversationState::pending_count`])
/// explicit: a failed turn leaves its queued messages pending for resend
/// on the next request. Content is plain teaching text only — no
/// timestamps, no ids — with the sole exception of the protocol-required
/// `tool_call_id` correlation field on tool exchanges.
#[derive(Debug, Clone, Default)]
pub struct ConversationState {
    history: Vec<ChatCompletionRequestMessage>,
    sent_count: usize,
}

impl ConversationState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queue one user message for the next request.
    pub fn queue_user(&mut self, text: &str) {
        let message = ChatCompletionRequestUserMessageArgs::default()
            .content(text)
            .build()
            .expect("user message always builds");
        self.history.push(message.into());
    }

    /// Queue a system-role note recording one studied card (front, back,
    /// and the grade label) so later turns sense what studying looks
    /// like. Plain text only: no card ids, no timestamps.
    pub fn queue_studied_card(&mut self, front: &str, back: &str, rating_label: &str) {
        self.queue_system_context(&format!(
            "Studied card — front: \"{front}\", back: \"{back}\", grade: {rating_label}"
        ));
    }

    /// Queue a free-form system-role context message.
    pub fn queue_system_context(&mut self, text: &str) {
        let message = ChatCompletionRequestSystemMessageArgs::default()
            .content(text)
            .build()
            .expect("system message always builds");
        self.history.push(message.into());
    }

    /// The full message list for one request: the per-turn `system`
    /// prompt first, then the entire queued history (sent prefix and
    /// pending suffix alike — the provider resends everything).
    pub fn messages_for_turn(&self, system: String) -> Vec<ChatCompletionRequestMessage> {
        let system_message = ChatCompletionRequestSystemMessageArgs::default()
            .content(system)
            .build()
            .expect("system message always builds")
            .into();
        let mut messages = vec![system_message];
        messages.extend(self.history.iter().cloned());
        messages
    }

    /// How many queued messages no completed turn has acknowledged yet.
    pub fn pending_count(&self) -> usize {
        self.history.len() - self.sent_count
    }

    /// Mark the whole current history as sent. Call only after a turn
    /// completes successfully.
    pub fn mark_sent(&mut self) {
        self.sent_count = self.history.len();
    }

    /// Record a completed plain assistant reply (skipped when empty, so
    /// a bare tool-call turn leaves no empty bubble in the transcript).
    pub fn record_assistant_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let message = ChatCompletionRequestAssistantMessageArgs::default()
            .content(text)
            .build()
            .expect("assistant message always builds");
        self.history.push(message.into());
    }

    /// Record one answered multi-call tool exchange: ONE assistant
    /// message carrying every call (with the model's pre-tool-call
    /// reply verbatim as content, or null when it had none), then one
    /// tool message per call, in order. Each call's provider id is the
    /// sole id exception to the no-ids rule, required by the protocol.
    pub fn record_tool_exchange(
        &mut self,
        assistant_text: &str,
        calls: &[(PendingToolCall, String)],
    ) {
        let assistant_content = if assistant_text.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::json!(assistant_text)
        };
        let mut values = vec![serde_json::json!({
            "role": "assistant",
            "content": assistant_content,
            "tool_calls": calls.iter().map(|(pending, _)| serde_json::json!({
                "id": pending.id,
                "type": "function",
                "function": {
                    "name": pending.call.name(),
                    "arguments": pending.call.arguments_json(),
                },
            })).collect::<Vec<_>>(),
        })];
        for (pending, result) in calls {
            values.push(serde_json::json!({
                "role": "tool",
                "tool_call_id": pending.id,
                "content": result,
            }));
        }
        for value in values {
            let message: ChatCompletionRequestMessage =
                serde_json::from_value(value).expect("tool exchange message is a chat message");
            self.history.push(message);
        }
    }
}

/// Stream one chat turn over `messages` with the tool definitions attached:
/// content deltas accumulate into the outcome text and are handed to `sink`
/// one call per delta (until the first tool delta truncates the rest),
/// and every accumulated tool call is parsed and returned typed, in
/// index order, with its id. A parse failure on any call is an error.
async fn stream_turn(
    client: &Client<OpenAIConfig>,
    model: &str,
    messages: Vec<ChatCompletionRequestMessage>,
    sink: &mut dyn FnMut(&str),
) -> anyhow::Result<TurnOutcome> {
    log_trace(&serde_json::json!({
        "event": "request",
        "model": model,
        "messages": serde_json::to_value(&messages).unwrap_or(serde_json::Value::Null),
    }));
    let result = stream_turn_inner(client, model, messages, sink).await;
    match &result {
        Ok(outcome) => {
            let tool_calls = if outcome.tool_calls.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::Value::Array(
                    outcome
                        .tool_calls
                        .iter()
                        .map(|pending| {
                            serde_json::to_value(&pending.call).unwrap_or(serde_json::Value::Null)
                        })
                        .collect(),
                )
            };
            log_trace(&serde_json::json!({
                "event": "outcome",
                "text": outcome.text,
                "tool_calls": tool_calls,
            }));
        }
        Err(err) => {
            log_trace(&serde_json::json!({
                "event": "error",
                "error": format!("{err}"),
            }));
        }
    }
    result
}

async fn stream_turn_inner(
    client: &Client<OpenAIConfig>,
    model: &str,
    messages: Vec<ChatCompletionRequestMessage>,
    sink: &mut dyn FnMut(&str),
) -> anyhow::Result<TurnOutcome> {
    let request = CreateChatCompletionRequestArgs::default()
        .model(model)
        .messages(messages)
        .tools(build_chat_tools()?)
        .stream(true)
        .build()
        .context("failed to build chat completion request")?;
    let mut stream = client
        .chat()
        .create_stream(request)
        .await
        .context("provider failed to start chat completion stream")?;

    let mut accumulator = TurnAccumulator::default();
    while let Some(chunk) = stream.next().await {
        let response = chunk.context("provider chat completion stream failed")?;
        let Some(choice) = response.choices.first() else {
            continue;
        };
        if let Some(content) = &choice.delta.content {
            let kept = accumulator.push_content(content);
            if let Some(kept) = kept {
                sink(kept);
            }
        }
        if let Some(deltas) = &choice.delta.tool_calls {
            for delta in deltas {
                accumulator.push_tool_delta(
                    delta.index,
                    delta.id.as_deref(),
                    delta
                        .function
                        .as_ref()
                        .and_then(|function| function.name.as_deref()),
                    delta
                        .function
                        .as_ref()
                        .and_then(|function| function.arguments.as_deref()),
                );
            }
        }
    }
    let TurnAccumulator {
        text, tool_calls, ..
    } = accumulator;

    // Every accumulated call is surfaced in index order; a parse
    // failure on any of them is an error.
    let mut calls = Vec::new();
    for first in tool_calls.into_values() {
        let parsed = parse_function_call(&first.name, &first.arguments).with_context(|| {
            format!(
                "failed to parse tool call '{}' (id: {})",
                first.name,
                first.id.as_deref().unwrap_or("<none>")
            )
        })?;
        calls.push(PendingToolCall {
            id: first.id.unwrap_or_default(),
            call: parsed,
        });
    }
    Ok(TurnOutcome {
        text,
        tool_calls: calls,
    })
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

    /// Build the provider client for this config, carrying the
    /// `x-opencode-session` header with this config's stable session id.
    pub fn build_client(&self) -> Client<OpenAIConfig> {
        let config = OpenAIConfig::new()
            .with_api_key(self.api_key.clone())
            .with_api_base(self.base_url.clone())
            .with_header(SESSION_HEADER, self.session_id.clone())
            .expect("session header value is always a valid header value");
        Client::with_config(config)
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

/// Incremental-text gate for one Rig streamed turn, mirroring
/// [`TurnAccumulator`]'s invariant: text fragments before the first
/// tool-call part are kept (and forwarded); anything arriving after a
/// tool-call part started is truncated.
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

/// Spike driver stepping a Rig `AgentRun` against the configured provider,
/// pausing at tool calls so a UI (or a test harness) decides execution.
/// Keeps [`run_turn`]/[`ConversationState`] untouched: migration is a later
/// slice once this stepping proves out live.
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
    /// is 8, enough for tool round-trips within one user turn.
    pub fn new(
        config: &ProviderConfig,
        system: impl Into<String>,
        history: Vec<RigMessage>,
        user_prompt: impl Into<String>,
    ) -> Self {
        let run = rig::run::AgentRun::new(RigMessage::user(user_prompt.into()))
            .with_history(history)
            .max_turns(8);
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
            r#"{"add_card":{"deck_name":"Fruits","front":"apple","back":"a round fruit"}}"#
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
            r#"{"add_card":{"deck_name":"Fruits","front":"apple","back":"a round fruit"}}"#,
        )
        .expect("deserialize add_card text");
        assert_eq!(card, add_card());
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
            r#"{"deck_name":"Fruits","front":"apple","back":"a round fruit"}"#,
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
        assert_eq!(names, ["add_deck", "add_card"]);

        let expected: [(&str, &[&str]); 2] = [
            ("add_deck", &["name", "description"]),
            ("add_card", &["deck_name", "front", "back"]),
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
                assert_eq!(
                    properties.get(*field).expect("property present")["type"],
                    "string"
                );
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
    fn accumulator_assembles_multiple_calls_and_truncates_between_them() {
        let mut accumulator = TurnAccumulator::default();
        assert_eq!(
            accumulator.push_content("Adding both: "),
            Some("Adding both: ")
        );
        accumulator.push_tool_delta(0, Some("call_1"), Some("add_card"), Some("{\"front\":"));
        // Text between/after tool calls is discarded entirely.
        assert_eq!(accumulator.push_content(" and also "), None);
        accumulator.push_tool_delta(1, Some("call_2"), Some("add_card"), Some("{\"front\":"));
        assert_eq!(accumulator.push_content("done"), None);
        accumulator.push_tool_delta(0, None, None, Some("\"appa\"}"));
        accumulator.push_tool_delta(1, None, None, Some("\"amma\"}"));

        assert_eq!(accumulator.text, "Adding both: ");
        let calls: Vec<&AccumulatedToolCall> = accumulator.tool_calls.values().collect();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].id.as_deref(), Some("call_1"));
        assert_eq!(calls[0].name, "add_card");
        assert_eq!(calls[0].arguments, "{\"front\":\"appa\"}");
        assert_eq!(calls[1].id.as_deref(), Some("call_2"));
        assert_eq!(calls[1].arguments, "{\"front\":\"amma\"}");
    }

    #[test]
    fn accumulator_truncates_content_after_first_tool_delta() {
        let mut accumulator = TurnAccumulator::default();
        assert_eq!(accumulator.push_content("Father is "), Some("Father is "));
        assert_eq!(accumulator.push_content("appa."), Some("appa."));

        accumulator.push_tool_delta(0, Some("call_1"), Some("add_card"), Some("{\"front\":"));

        // Content emitted after the tool call is discarded entirely:
        // neither forwarded to the sink nor kept in the outcome text.
        assert_eq!(accumulator.push_content(" repeated explanation"), None);
        assert_eq!(accumulator.push_content(" more"), None);
        assert_eq!(accumulator.text, "Father is appa.");

        // Tool fragments assemble by index across deltas.
        accumulator.push_tool_delta(0, None, None, Some("\"appa\"}"));
        let first = accumulator
            .tool_calls
            .values()
            .next()
            .expect("assembled tool call");
        assert_eq!(first.id.as_deref(), Some("call_1"));
        assert_eq!(first.name, "add_card");
        assert_eq!(first.arguments, "{\"front\":\"appa\"}");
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

    fn message_shape(
        messages: &[ChatCompletionRequestMessage],
    ) -> Vec<(String, serde_json::Value)> {
        messages
            .iter()
            .map(|message| {
                let value = serde_json::to_value(message).expect("chat message serializes");
                (
                    value["role"].as_str().expect("role present").to_string(),
                    value["content"].clone(),
                )
            })
            .collect()
    }

    #[test]
    fn conversation_queues_studied_and_user_in_order_with_sent_marking() {
        let mut conversation = ConversationState::new();
        conversation.queue_studied_card("hello", "vannakkam", "Good");
        conversation.queue_user("How do you say father?");
        assert_eq!(conversation.pending_count(), 2);

        let messages = conversation.messages_for_turn("sys".to_string());
        let shape = message_shape(&messages);
        assert_eq!(shape.len(), 3, "system prompt plus the queued history");
        assert_eq!(shape[0], ("system".to_string(), serde_json::json!("sys")));
        // Exact studied-card note: front/back/grade, no ids or timestamps.
        assert_eq!(
            shape[1],
            (
                "system".to_string(),
                serde_json::json!(
                    "Studied card — front: \"hello\", back: \"vannakkam\", grade: Good"
                )
            )
        );
        assert_eq!(
            shape[2],
            (
                "user".to_string(),
                serde_json::json!("How do you say father?")
            )
        );

        conversation.mark_sent();
        assert_eq!(conversation.pending_count(), 0);
        conversation.queue_user("and mother?");
        assert_eq!(conversation.pending_count(), 1);
        // Full history is resent regardless of sent marking.
        assert_eq!(conversation.messages_for_turn("sys".to_string()).len(), 4);
    }

    #[test]
    fn conversation_records_tool_exchange_with_verbatim_assistant_text() {
        let mut conversation = ConversationState::new();
        conversation.queue_user("add a deck and a card");
        conversation.record_tool_exchange(
            "Father is appa.",
            &[
                (
                    PendingToolCall {
                        id: "call_1".to_string(),
                        call: add_deck(),
                    },
                    "Deck 'Fruits' created".to_string(),
                ),
                (
                    PendingToolCall {
                        id: "call_2".to_string(),
                        call: add_card(),
                    },
                    "Card added to 'Fruits'".to_string(),
                ),
            ],
        );
        conversation.record_assistant_text("");
        conversation.record_assistant_text("Done!");

        let messages = conversation.messages_for_turn("sys".to_string());
        let values: Vec<serde_json::Value> = messages
            .iter()
            .map(|message| serde_json::to_value(message).expect("serializes"))
            .collect();
        let roles: Vec<&str> = values
            .iter()
            .map(|value| value["role"].as_str().expect("role present"))
            .collect();
        assert_eq!(
            roles,
            ["system", "user", "assistant", "tool", "tool", "assistant"]
        );
        // One assistant message carries both calls; its content is the
        // original pre-tool reply verbatim.
        assert_eq!(values[2]["content"], "Father is appa.");
        let calls = values[2]["tool_calls"].as_array().expect("two tool calls");
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0]["id"], "call_1");
        assert_eq!(calls[0]["type"], "function");
        assert_eq!(calls[0]["function"]["name"], "add_deck");
        let arguments: serde_json::Value = serde_json::from_str(
            calls[0]["function"]["arguments"]
                .as_str()
                .expect("arguments"),
        )
        .expect("arguments are JSON");
        assert_eq!(arguments["name"], "Fruits");
        assert_eq!(calls[1]["id"], "call_2");
        assert_eq!(calls[1]["function"]["name"], "add_card");
        // One tool result per call, in order.
        assert_eq!(values[3]["tool_call_id"], "call_1");
        assert_eq!(values[3]["content"], "Deck 'Fruits' created");
        assert_eq!(values[4]["tool_call_id"], "call_2");
        assert_eq!(values[4]["content"], "Card added to 'Fruits'");
        assert_eq!(values[5]["content"], "Done!");

        // An empty original reply records null assistant content.
        let mut silent = ConversationState::new();
        silent.record_tool_exchange(
            "",
            &[(
                PendingToolCall {
                    id: "call_3".to_string(),
                    call: add_card(),
                },
                "Card added to 'Fruits'".to_string(),
            )],
        );
        let silent_messages = silent.messages_for_turn("sys".to_string());
        let silent_values: Vec<serde_json::Value> = silent_messages
            .iter()
            .map(|message| serde_json::to_value(message).expect("serializes"))
            .collect();
        assert_eq!(silent_values[1]["content"], serde_json::Value::Null);
    }
}
