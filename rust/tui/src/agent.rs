//! Typed tool calls and the prompting turn that intercepts them.
//!
//! A [`ToolCall`] is a harness operation the model asks to perform (add a
//! deck, add a card) rather than text to display. [`run_turn`] streams one
//! provider turn with the tool definitions attached and returns any tool
//! call the model emitted as a typed [`ToolCall`]; executing it (in SQL, via
//! `srs_db`) is a later slice.

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{anyhow, Context};
use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionRequestMessage, ChatCompletionRequestSystemMessageArgs,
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

/// The result of one [`run_turn`]: the streamed assistant `text` (possibly
/// empty when the model answered with a tool call instead), the typed
/// `tool_call` if the model emitted one, and that first call's provider
/// `tool_call_id` (needed to answer it with a tool result; `None` when the
/// model emitted no call or the call carried no id).
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub text: String,
    pub tool_call: Option<ToolCall>,
    pub tool_call_id: Option<String>,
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
/// and the concatenated `arguments` fragments). At stream end, the FIRST
/// accumulated call (lowest index) is parsed via [`parse_function_call`]
/// and returned as `Some`, with its accumulated id as `tool_call_id`; a
/// parse failure is an error. Additional parallel calls are ignored in
/// this slice. No tool call yields `None`.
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
    stream_turn(client, model, messages, sink).await
}

/// Run one streaming follow-up turn that answers an earlier tool call with
/// its `result`: the request carries `[system, user, assistant(tool_calls),
/// tool{tool_call_id, content: result}]`, so the model sees the call it made
/// and what came of approving, rejecting, or failing it. Content deltas go
/// to `sink` exactly as in [`run_turn`]; a further tool call in the reply
/// is again returned typed in the outcome.
#[allow(clippy::too_many_arguments)]
pub async fn run_turn_with_tool_result(
    client: &Client<OpenAIConfig>,
    model: &str,
    system: &str,
    user: &str,
    assistant_text: &str,
    tool_call_id: &str,
    tool_call: &ToolCall,
    result: &str,
    sink: &mut dyn FnMut(&str),
) -> anyhow::Result<TurnOutcome> {
    let messages = build_followup_messages(
        system,
        user,
        assistant_text,
        tool_call_id,
        tool_call,
        result,
    )?;
    stream_turn(client, model, messages, sink).await
}

/// The `[system, user, assistant(tool_calls), tool]` message list answering
/// `tool_call` with `result`, as typed provider messages. The assistant and
/// tool messages are built from their JSON wire shapes (see
/// [`build_followup_message_values`]).
fn build_followup_messages(
    system: &str,
    user: &str,
    assistant_text: &str,
    tool_call_id: &str,
    tool_call: &ToolCall,
    result: &str,
) -> anyhow::Result<Vec<ChatCompletionRequestMessage>> {
    build_followup_message_values(
        system,
        user,
        assistant_text,
        tool_call_id,
        tool_call,
        result,
    )
    .into_iter()
    .map(|value| serde_json::from_value(value).context("follow-up message is not a chat message"))
    .collect()
}

/// The follow-up message list as JSON values: system and user text, the
/// assistant message carrying the one tool call (id, function name, and
/// JSON-string arguments), and the tool message with the call's result.
/// Factored out as plain values so the construction is testable without a
/// provider.
fn build_followup_message_values(
    system: &str,
    user: &str,
    assistant_text: &str,
    tool_call_id: &str,
    tool_call: &ToolCall,
    result: &str,
) -> Vec<serde_json::Value> {
    // The assistant message carries the model's pre-tool-call reply
    // verbatim so the follow-up does not re-derive/repeat it; an empty
    // original reply keeps today's null content.
    let assistant_content = if assistant_text.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::json!(assistant_text)
    };
    vec![
        serde_json::json!({ "role": "system", "content": system }),
        serde_json::json!({ "role": "user", "content": user }),
        serde_json::json!({
            "role": "assistant",
            "content": assistant_content,
            "tool_calls": [{
                "id": tool_call_id,
                "type": "function",
                "function": {
                    "name": tool_call.name(),
                    "arguments": tool_call.arguments_json(),
                },
            }],
        }),
        serde_json::json!({
            "role": "tool",
            "tool_call_id": tool_call_id,
            "content": result,
        }),
    ]
}

/// Stream one chat turn over `messages` with the tool definitions attached:
/// content deltas accumulate into the outcome text and are handed to `sink`
/// one call per delta, and the first accumulated tool call (lowest index)
/// is parsed and returned typed, with its id. A parse failure is an error;
/// additional parallel calls are ignored.
async fn stream_turn(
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

    // Only the first (lowest-index) parallel call is surfaced this slice;
    // any additional calls are ignored.
    let (tool_call, tool_call_id) = match tool_calls.into_values().next() {
        Some(first) => {
            let call_id = first.id.clone();
            let parsed = parse_function_call(&first.name, &first.arguments).with_context(|| {
                format!(
                    "failed to parse tool call '{}' (id: {})",
                    first.name,
                    first.id.as_deref().unwrap_or("<none>")
                )
            })?;
            (Some(parsed), call_id)
        }
        None => (None, None),
    };
    Ok(TurnOutcome {
        text,
        tool_call,
        tool_call_id,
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
    fn followup_values_carry_roles_call_and_result() {
        let values = build_followup_message_values(
            "sys",
            "add a deck",
            "Father is appa.",
            "call_1",
            &add_deck(),
            "Deck 'Fruits' created (abc)",
        );
        assert_eq!(values.len(), 4);
        let roles: Vec<&str> = values
            .iter()
            .map(|value| value["role"].as_str().expect("role present"))
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool"]);
        let call = &values[2]["tool_calls"][0];
        assert_eq!(call["id"], "call_1");
        assert_eq!(call["type"], "function");
        assert_eq!(call["function"]["name"], "add_deck");
        let arguments: serde_json::Value =
            serde_json::from_str(call["function"]["arguments"].as_str().expect("arguments"))
                .expect("arguments are JSON");
        assert_eq!(arguments["name"], "Fruits");
        assert_eq!(values[3]["tool_call_id"], "call_1");
        assert_eq!(values[3]["content"], "Deck 'Fruits' created (abc)");
        // The assistant message carries the original pre-tool reply so
        // the model does not repeat itself in the follow-up.
        assert_eq!(values[2]["content"], "Father is appa.");
        let silent = build_followup_message_values(
            "sys",
            "add a deck",
            "",
            "call_1",
            &add_deck(),
            "Deck 'Fruits' created (abc)",
        );
        assert_eq!(silent[2]["content"], serde_json::Value::Null);

        // The typed conversion accepts the same values.
        let messages = build_followup_messages(
            "sys",
            "add a card",
            "Here is the card.",
            "call_2",
            &add_card(),
            "Card added to 'Fruits' (abc)",
        )
        .expect("follow-up values convert to chat messages");
        assert_eq!(messages.len(), 4);
    }
}
