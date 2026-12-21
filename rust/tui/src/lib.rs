//! Chat UI components: messages, history, input, and bubbles.
//!
//! [`chat::chat_view::ChatView`] is the plain history/input composition root
//! for simple chat screens; custom shells (review modes, streaming) compose
//! [`chat::chat_history::ChatHistory`] and [`chat::chat_input::ChatInput`]
//! directly.

pub mod agent;
pub mod chat;
