use ratatui::text::Text;

/// A flashcard under review.
///
/// Front and back are native `Text` so bubbles can wrap them directly
/// without flattening styles through `String`.
#[derive(Debug, Clone)]
pub struct Card {
    pub id: String,
    pub front: Text<'static>,
    pub back: Text<'static>,
}

/// Self-assessed recall quality.
#[derive(Debug, Clone, Copy)]
pub enum Rating {
    Again,
    Hard,
    Good,
    Easy,
}

/// Where the review stands. The bubble is a dumb snapshot renderer over this.
#[derive(Debug, Clone, Copy)]
pub enum CardReviewPhase {
    Prompting,
    Revealed,
    Graded(Rating),
}

/// Card plus its current review phase. Lives in `MessageContent`.
#[derive(Debug, Clone)]
pub struct CardReviewState {
    pub card: Card,
    pub phase: CardReviewPhase,
}
