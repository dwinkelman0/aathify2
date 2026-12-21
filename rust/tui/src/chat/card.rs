use ratatui::{style::Color, text::Text};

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

impl Rating {
    pub fn label(self) -> &'static str {
        match self {
            Rating::Again => "Again",
            Rating::Hard => "Hard",
            Rating::Good => "Good",
            Rating::Easy => "Easy",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Rating::Again => Color::LightRed,
            Rating::Hard => Color::LightYellow,
            Rating::Good => Color::LightGreen,
            Rating::Easy => Color::LightCyan,
        }
    }
}

impl CardReviewState {
    pub fn shows_back(&self) -> bool {
        match self.phase {
            CardReviewPhase::Prompting => false,
            CardReviewPhase::Revealed | CardReviewPhase::Graded(_) => true,
        }
    }

    pub fn rating(&self) -> Option<Rating> {
        match self.phase {
            CardReviewPhase::Graded(rating) => Some(rating),
            CardReviewPhase::Prompting | CardReviewPhase::Revealed => None,
        }
    }
}
