//! App shell: top-level state and deck selection context.

/// Which deck the user is studying/chat about, if any.
#[derive(Debug, Default, Clone)]
pub struct AppContext {
    /// Selected deck id, if one is selected.
    pub deck_id: Option<String>,
}

impl AppContext {
    /// Create an empty context with no deck selected.
    pub fn new() -> Self {
        Self::default()
    }
}

/// Top-level application state.
#[derive(Debug, Default)]
pub struct App {
    /// Shared context (deck selection, etc.).
    pub context: AppContext,
}

impl App {
    /// Create a new app with an empty context.
    pub fn new() -> Self {
        Self::default()
    }
}
