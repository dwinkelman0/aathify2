use std::time::Duration;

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
    /// Planned interval to the next review in days. `None` until the card
    /// is graded with a plan; the bubble then shows it on the rating line,
    /// colored by [`next_review_color`].
    pub next_interval_days: Option<f64>,
}

/// Window separating "later today" from "next day+" next reviews.
///
/// Matches the default review profile's `status_window_hours` (6) in
/// `flyway/migrations/V5__review_timing.sql` — the profile the frontend
/// passes to `deck_review_status` by name. If that seeded value
/// changes, change this const together with it.
pub const NEXT_REVIEW_SOON_WINDOW: Duration = Duration::from_secs(6 * 3600);

/// The frontend's chosen review profile, passed to SQL by name
/// (`plan_review`/`deck_review_status`); the `review_profiles` row
/// (seeded in V5) holds every scheduling parameter behind that name.
///
/// The default is the Anki-calibrated `anki` profile (the example/demo
/// default); the `default` profile row remains seeded in V5 for
/// callers that pass it explicitly by name.
#[derive(Debug, Clone)]
pub struct ReviewTiming {
    pub profile: String,
    /// Horizon in days for the workload forecast shown in the status bar.
    pub forecast_days: u32,
}

impl Default for ReviewTiming {
    fn default() -> Self {
        Self {
            profile: String::from("anki"),
            forecast_days: 7,
        }
    }
}

/// Red: the "due now" chip color on the deck status line (overdue
/// cards). NOT used for sub-hour next-review intervals — a scheduled
/// learning step is not alarming; see [`NEUTRAL_COLOR`].
pub const SOON_COLOR: Color = Color::LightRed;
/// Neutral gray: a next review under an hour out (a learning step such
/// as 1m/10m, scheduled — not overdue). Used as fg on the dark card
/// bubble and as bg (with black fg) for the "next card due in …" chip.
pub const NEUTRAL_COLOR: Color = Color::Gray;
/// Yellow: a next review later today (at most [`NEXT_REVIEW_SOON_WINDOW`])
/// — also the "due within 6h" chip color.
pub const TODAY_COLOR: Color = Color::LightYellow;
/// Green: a next review a day or more out — also the "reviewed recently"
/// chip color, closing the same red/yellow/green scheme.
pub const LATER_COLOR: Color = Color::LightGreen;

/// Color for a next-review interval, by the shared time thresholds:
/// neutral gray under an hour (a scheduled learning step, not overdue),
/// yellow at most [`NEXT_REVIEW_SOON_WINDOW`] (later today, the same
/// window passed to `deck_review_status`), green beyond (next day+).
pub fn next_review_color(interval_days: f64) -> Color {
    let minutes = interval_days * 1440.0;
    if minutes < 60.0 {
        NEUTRAL_COLOR
    } else if minutes <= NEXT_REVIEW_SOON_WINDOW.as_secs() as f64 / 60.0 {
        TODAY_COLOR
    } else {
        LATER_COLOR
    }
}

/// Human-readable wait until the next review for a planned interval in
/// days: minutes under an hour (`14m`, floored at `1m`), hours under two
/// days (`6h`), whole days from two days up (`3d`).
pub fn format_review_interval(days: f64) -> String {
    let total_minutes = (days * 1440.0).round() as i64;
    if total_minutes < 60 {
        format!("{}m", total_minutes.max(1))
    } else if total_minutes < 48 * 60 {
        format!("{}h", (total_minutes as f64 / 60.0).round() as i64)
    } else {
        format!("{}d", (total_minutes as f64 / 1440.0).round() as i64)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_review_interval_buckets_minutes_hours_days() {
        // Again's 0.01-day step is 14.4 minutes.
        assert_eq!(format_review_interval(0.01), "14m");
        // A sub-minute interval must not read "0m".
        assert_eq!(format_review_interval(0.0001), "1m");
        assert_eq!(format_review_interval(0.25), "6h");
        assert_eq!(format_review_interval(1.0), "24h");
        assert_eq!(format_review_interval(3.0), "3d");
        assert_eq!(format_review_interval(7.0), "7d");
        // Threshold: 47h stays in the hour bucket, 48h flips to days.
        assert_eq!(format_review_interval(47.0 / 24.0), "47h");
        assert_eq!(format_review_interval(2.0), "2d");
    }

    #[test]
    fn next_review_color_marks_neutral_today_later() {
        // Sub-hour is a scheduled learning step: neutral, never the
        // overdue red reserved for the "due now" chip.
        assert_eq!(next_review_color(59.0 / 1440.0), NEUTRAL_COLOR);
        assert_ne!(next_review_color(59.0 / 1440.0), SOON_COLOR);
        assert_eq!(next_review_color(60.0 / 1440.0), TODAY_COLOR);
        assert_eq!(next_review_color(0.25), TODAY_COLOR);
        assert_eq!(next_review_color(6.0 / 24.0), TODAY_COLOR);
        assert_eq!(next_review_color(361.0 / 1440.0), LATER_COLOR);
    }
}
