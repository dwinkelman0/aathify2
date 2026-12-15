//! Minimal TUI skeleton: app shell, study queue, chat engine, and views.
//!
//! No DB/LLM wiring yet; stubs only.

pub mod app;
pub mod chat;
pub mod study;
pub mod views;

pub use app::{App, AppContext};
pub use study::QuizEngine;
