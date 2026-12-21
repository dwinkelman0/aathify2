//! App shell: top-level state and deck selection context.

#[derive(Debug, Default, Clone)]
pub struct AppContext {
    pub deck_id: Option<String>,
}

impl AppContext {
    pub fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Default)]
pub struct App {
    pub context: AppContext,
}

impl App {
    pub fn new() -> Self {
        Self::default()
    }
}
