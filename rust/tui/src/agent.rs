//! Typed tool calls and the prompting turn that intercepts them.
//!
//! A [`ToolCall`] is a harness operation the model asks to perform (add a
//! deck, add a card) rather than text to display. [`run_turn`] streams one
//! provider turn with the tool definitions attached and returns any tool
//! call the model emitted as a typed [`ToolCall`]; executing it (in SQL, via
//! `srs_db`) is a later slice.

use std::collections::BTreeMap;

use anyhow::{anyhow, Context};
use async_openai::{
    config::OpenAIConfig,
    types::chat::{
        ChatCompletionRequestSystemMessageArgs, ChatCompletionRequestUserMessageArgs,
        ChatCompletionTools, CreateChatCompletionRequestArgs,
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
/// empty when the model answered with a tool call instead) and the typed
/// `tool_call`, if the model emitted one.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnOutcome {
    pub text: String,
    pub tool_call: Option<ToolCall>,
}

/// A streamed tool call being reassembled from its deltas.
struct AccumulatedToolCall {
    id: Option<String>,
    name: String,
    arguments: String,
}

/// Run one streaming chat turn with the tool definitions attached and
/// intercept any tool call the model emits.
///
/// Content deltas accumulate into `text`; tool-call deltas accumulate by
/// index (id, function name, and the concatenated `arguments` fragments).
/// At stream end, the FIRST accumulated call (lowest index) is parsed via
/// [`parse_function_call`] and returned as `Some`; a parse failure is an
/// error. Additional parallel calls are ignored in this slice. No tool
/// call yields `None`.
pub async fn run_turn(
    client: &Client<OpenAIConfig>,
    model: &str,
    system: &str,
    user: &str,
) -> anyhow::Result<TurnOutcome> {
    let request = CreateChatCompletionRequestArgs::default()
        .model(model)
        .messages([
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
        ])
        .tools(build_chat_tools()?)
        .stream(true)
        .build()
        .context("failed to build chat completion request")?;
    let mut stream = client
        .chat()
        .create_stream(request)
        .await
        .context("provider failed to start chat completion stream")?;

    let mut text = String::new();
    let mut tool_calls: BTreeMap<u32, AccumulatedToolCall> = BTreeMap::new();
    while let Some(chunk) = stream.next().await {
        let response = chunk.context("provider chat completion stream failed")?;
        let Some(choice) = response.choices.first() else {
            continue;
        };
        if let Some(content) = &choice.delta.content {
            text.push_str(content);
        }
        if let Some(deltas) = &choice.delta.tool_calls {
            for delta in deltas {
                let accumulated =
                    tool_calls
                        .entry(delta.index)
                        .or_insert_with(|| AccumulatedToolCall {
                            id: None,
                            name: String::new(),
                            arguments: String::new(),
                        });
                if delta.id.is_some() {
                    accumulated.id.clone_from(&delta.id);
                }
                if let Some(function) = &delta.function {
                    if let Some(name) = &function.name {
                        accumulated.name.push_str(name);
                    }
                    if let Some(arguments) = &function.arguments {
                        accumulated.arguments.push_str(arguments);
                    }
                }
            }
        }
    }

    // Only the first (lowest-index) parallel call is surfaced this slice;
    // any additional calls are ignored.
    let tool_call = match tool_calls.into_values().next() {
        Some(first) => Some(
            parse_function_call(&first.name, &first.arguments).with_context(|| {
                format!(
                    "failed to parse tool call '{}' (id: {})",
                    first.name,
                    first.id.as_deref().unwrap_or("<none>")
                )
            })?,
        ),
        None => None,
    };
    Ok(TurnOutcome { text, tool_call })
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
}
