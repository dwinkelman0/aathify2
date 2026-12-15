//! Study queue stub: ordered card ids with a current pointer and grading.

/// Minimal quiz engine over a queue of card ids.
#[derive(Debug, Default)]
pub struct QuizEngine {
    /// Ordered queue of card ids awaiting review.
    queue: Vec<String>,
    /// Currently shown card id, if any.
    current: Option<String>,
}

impl QuizEngine {
    /// Create an empty quiz engine.
    pub fn new() -> Self {
        Self::default()
    }

    /// Load a queue of card ids, resetting the current card.
    pub fn load(&mut self, card_ids: Vec<String>) {
        self.queue = card_ids;
        self.current = None;
    }

    /// Advance to the next card, returning its id if one remains.
    pub fn advance(&mut self) -> Option<&str> {
        if self.queue.is_empty() {
            self.current = None;
            None
        } else {
            let id = self.queue.remove(0);
            self.current = Some(id);
            self.current.as_deref()
        }
    }

    /// Record a grade for the current card (stub: clears current).
    pub fn grade(&mut self, _grade: u8) {
        self.current = None;
    }

    /// The currently shown card id, if any.
    pub fn current(&self) -> Option<&str> {
        self.current.as_deref()
    }
}
