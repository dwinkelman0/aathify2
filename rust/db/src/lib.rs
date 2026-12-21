use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use tokio_postgres::{Client, NoTls, Row};
use uuid::Uuid;

/// One row of `cards` as needed by callers/tests.
#[derive(Debug, PartialEq, Clone)]
pub struct CardRow {
    pub id: Uuid,
    pub deck_id: Uuid,
    pub state: String,
    pub interval_days: f64,
    pub reps: i32,
    pub lapses: i32,
    pub last_reviewed_at: Option<DateTime<Utc>>,
    pub stability: Option<f64>,
    pub difficulty: Option<f64>,
}

/// All 16 `apply_review_push` inputs (ids typed, rest raw passthrough).
#[derive(Debug, Clone)]
pub struct ReviewInput {
    pub review_id: Uuid,
    pub card_id: Uuid,
    pub reviewed_at: DateTime<Utc>,
    pub rating: i16,
    pub requested_retention: f64,
    pub interval_before: f64,
    pub interval_after: f64,
    pub ease_before: f64,
    pub ease_after: f64,
    pub stability_before: Option<f64>,
    pub stability_after: Option<f64>,
    pub difficulty_before: Option<f64>,
    pub difficulty_after: Option<f64>,
    pub duration_ms: i32,
    pub metadata: JsonValue,
    pub origin_node_id: Option<Uuid>,
}

/// Planned scheduling values for one grade, computed by SQL `plan_review`.
#[derive(Debug, PartialEq, Clone)]
pub struct ReviewPlan {
    pub interval_after: f64,
    pub ease_after: f64,
}

/// The next card due for review in a deck (front/back included, unlike `CardRow`).
#[derive(Debug, PartialEq, Clone)]
pub struct DueCard {
    pub id: Uuid,
    pub deck_id: Uuid,
    pub front: String,
    pub back: String,
    pub due_at: DateTime<Utc>,
    pub state: String,
    /// Prior scheduling values the caller needs to build the next review.
    pub interval_days: f64,
    pub ease_factor: f64,
}

/// One row of `decks` for the deck picker.
#[derive(Debug, PartialEq, Clone)]
pub struct Deck {
    pub id: Uuid,
    pub name: String,
    pub description: String,
}

/// One card row of a deck, for session-context snapshots.
#[derive(Debug, PartialEq, Clone)]
pub struct DeckCard {
    pub id: Uuid,
    pub front: String,
    pub back: String,
}

/// One dynamic tag axis (e.g. `part_of_speech`, `usage`).
#[derive(Debug, PartialEq, Clone)]
pub struct TagKey {
    pub name: String,
    pub description: String,
}

/// One tag value, scoped to its key.
#[derive(Debug, PartialEq, Clone)]
pub struct Tag {
    pub id: Uuid,
    pub key_name: String,
    pub name: String,
}

/// One (key, value) pair carried by a card.
#[derive(Debug, PartialEq, Clone)]
pub struct CardTag {
    pub key_name: String,
    pub tag_name: String,
}

/// One day of the workload forecast: expected reviews at `day_offset`
/// days from today (prototype Good-path simulation, see SQL).
#[derive(Debug, PartialEq, Clone)]
pub struct DayForecast {
    pub day_offset: i32,
    pub expected_cards: f64,
}

/// Due/total card counts plus the next future due time for one deck.
#[derive(Debug, PartialEq, Clone)]
pub struct DeckProgress {
    pub due_count: i64,
    pub total_count: i64,
    pub next_due_at: Option<DateTime<Utc>>,
}

/// Review-status bucket counts for one deck (SQL `deck_review_status`):
/// cards due now, due within the caller-supplied window, and reviewed
/// within that window that are not due again for at least the window,
/// plus the next future due time — `None` when nothing is scheduled
/// ahead. The window width comes from the named review profile.
#[derive(Debug, PartialEq, Clone)]
pub struct DeckReviewStatus {
    pub immediate_count: i64,
    pub due_within_window_count: i64,
    pub recently_reviewed_count: i64,
    pub next_due_at: Option<DateTime<Utc>>,
}

/// Map one `next_due_card`(-filtered) result row to a [`DueCard`].
fn map_due_card(row: &Row) -> DueCard {
    DueCard {
        id: row.get(0),
        deck_id: row.get(1),
        front: row.get(2),
        back: row.get(3),
        due_at: row.get(4),
        state: row.get(5),
        interval_days: row.get(6),
        ease_factor: row.get(7),
    }
}

/// Thin wrapper around a `tokio-postgres` client.
pub struct DbSession {
    client: Client,
}

impl DbSession {
    /// Connect to Postgres at `database_url`.
    pub async fn connect(database_url: &str) -> Result<Self> {
        let (client, connection) = tokio_postgres::connect(database_url, NoTls).await?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(Self { client })
    }

    /// Insert a deck, returning its id.
    pub async fn create_deck(&self, name: &str, description: Option<&str>) -> Result<Uuid> {
        let row = self
            .client
            .query_one("SELECT create_deck($1, $2)", &[&name, &description])
            .await?;
        Ok(row.get(0))
    }

    /// Rename a deck.
    pub async fn rename_deck(&self, id: Uuid, name: &str) -> Result<()> {
        self.client
            .execute("SELECT rename_deck($1, $2)", &[&id, &name])
            .await?;
        Ok(())
    }

    /// Delete a deck (cascades to cards).
    /// Replace one deck's description.
    pub async fn update_deck_description(&self, deck_id: Uuid, description: &str) -> Result<()> {
        self.client
            .execute(
                "SELECT update_deck_description($1, $2)",
                &[&deck_id, &description],
            )
            .await?;
        Ok(())
    }

    pub async fn delete_deck(&self, id: Uuid) -> Result<()> {
        self.client
            .execute("SELECT delete_deck($1)", &[&id])
            .await?;
        Ok(())
    }

    /// Insert a card in `new` state, returning its id.
    pub async fn create_card(&self, deck_id: Uuid, front: &str, back: &str) -> Result<Uuid> {
        let row = self
            .client
            .query_one("SELECT create_card($1, $2, $3)", &[&deck_id, &front, &back])
            .await?;
        Ok(row.get(0))
    }

    /// Replace a card's front/back text.
    pub async fn update_card_content(&self, id: Uuid, front: &str, back: &str) -> Result<()> {
        self.client
            .execute(
                "SELECT update_card_content($1, $2, $3)",
                &[&id, &front, &back],
            )
            .await?;
        Ok(())
    }

    /// Set a card's scheduling state; the `cards.state` CHECK constraint
    /// ('new', 'learning', 'review', 'relearning') rejects anything else.
    pub async fn set_card_state(&self, id: Uuid, state: &str) -> Result<()> {
        self.client
            .execute("SELECT set_card_state($1, $2)", &[&id, &state])
            .await?;
        Ok(())
    }

    /// Delete a card (cascades to reviews).
    pub async fn delete_card(&self, id: Uuid) -> Result<()> {
        self.client
            .execute("SELECT delete_card($1)", &[&id])
            .await?;
        Ok(())
    }

    /// Forward a review to `apply_review_push`; returns true when newly applied.
    pub async fn push_review(&self, input: ReviewInput) -> Result<bool> {
        let row = self
            .client
            .query_one(
                "SELECT apply_review_push($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
                &[
                    &input.review_id,
                    &input.card_id,
                    &input.reviewed_at,
                    &input.rating,
                    &input.requested_retention,
                    &input.interval_before,
                    &input.interval_after,
                    &input.ease_before,
                    &input.ease_after,
                    &input.stability_before,
                    &input.stability_after,
                    &input.difficulty_before,
                    &input.difficulty_after,
                    &input.duration_ms,
                    &input.metadata,
                    &input.origin_node_id,
                ],
            )
            .await?;
        Ok(row.get(0))
    }

    /// Fetch the interval/ease the SQL planner schedules for grading
    /// `card_id` with `rating` (1..=4) under the named review profile
    /// (all scheduling parameters live in SQL's `review_profiles`).
    /// Errors when the card or the profile does not exist.
    pub async fn plan_review(
        &self,
        card_id: Uuid,
        rating: i16,
        profile: &str,
    ) -> Result<ReviewPlan> {
        let row = self
            .client
            .query_one(
                "SELECT * FROM plan_review($1, $2, $3)",
                &[&card_id, &rating, &profile],
            )
            .await?;
        Ok(ReviewPlan {
            interval_after: row.get(0),
            ease_after: row.get(1),
        })
    }

    /// Stamp a successful sync for `local_node_id`.
    pub async fn record_sync(&self, local_node_id: Uuid, sync_at: DateTime<Utc>) -> Result<()> {
        self.client
            .execute(
                "SELECT record_successful_sync($1, $2)",
                &[&local_node_id, &sync_at],
            )
            .await?;
        Ok(())
    }

    /// Fetch a card snapshot row.
    pub async fn get_card(&self, id: Uuid) -> Result<CardRow> {
        let row = self
            .client
            .query_one("SELECT * FROM get_card($1)", &[&id])
            .await?;
        Ok(CardRow {
            id: row.get(0),
            deck_id: row.get(1),
            state: row.get(2),
            interval_days: row.get(3),
            reps: row.get(4),
            lapses: row.get(5),
            last_reviewed_at: row.get(6),
            stability: row.get(7),
            difficulty: row.get(8),
        })
    }

    /// Count reviews for one card.
    pub async fn count_reviews_for_card(&self, id: Uuid) -> Result<i64> {
        let row = self
            .client
            .query_one("SELECT count_reviews_for_card($1)", &[&id])
            .await?;
        Ok(row.get(0))
    }

    /// Count cards in one deck.
    pub async fn count_cards_in_deck(&self, deck_id: Uuid) -> Result<i64> {
        let row = self
            .client
            .query_one("SELECT count_cards_in_deck($1)", &[&deck_id])
            .await?;
        Ok(row.get(0))
    }

    /// Fetch the card in one deck with the oldest `due_at` that is due now.
    pub async fn next_due_card(&self, deck_id: Uuid) -> Result<Option<DueCard>> {
        let row = self
            .client
            .query_opt("SELECT * FROM next_due_card($1)", &[&deck_id])
            .await?;
        Ok(row.map(|row| map_due_card(&row)))
    }

    /// Next due card matching a study filter: empty `deck_ids` means all
    /// decks; `tag_filter` maps tag keys to accepted values (OR within a
    /// key, AND across keys; `{}` means no tag restriction).
    pub async fn next_due_card_filtered(
        &self,
        deck_ids: &[Uuid],
        tag_filter: &JsonValue,
    ) -> Result<Option<DueCard>> {
        let row = self
            .client
            .query_opt(
                "SELECT * FROM next_due_card_filtered($1, $2)",
                &[&deck_ids, &tag_filter],
            )
            .await?;
        Ok(row.map(|row| map_due_card(&row)))
    }

    /// List all decks ordered by name.
    pub async fn list_decks(&self) -> Result<Vec<Deck>> {
        let rows = self.client.query("SELECT * FROM list_decks()", &[]).await?;
        Ok(rows
            .iter()
            .map(|row| Deck {
                id: row.get(0),
                name: row.get(1),
                description: row.get(2),
            })
            .collect())
    }

    /// All cards in one deck, ordered by front.
    pub async fn list_cards_in_deck(&self, deck_id: Uuid) -> Result<Vec<DeckCard>> {
        let rows = self
            .client
            .query("SELECT * FROM list_cards_in_deck($1)", &[&deck_id])
            .await?;
        Ok(rows
            .iter()
            .map(|row| DeckCard {
                id: row.get(0),
                front: row.get(1),
                back: row.get(2),
            })
            .collect())
    }

    /// Due/total card counts and the next future due time for one deck.
    pub async fn deck_progress(&self, deck_id: Uuid) -> Result<DeckProgress> {
        let row = self
            .client
            .query_one("SELECT * FROM deck_progress($1)", &[&deck_id])
            .await?;
        Ok(DeckProgress {
            due_count: row.get(0),
            total_count: row.get(1),
            next_due_at: row.get(2),
        })
    }

    /// Review-status bucket counts and next future due time for one
    /// deck, under the named review profile (its `status_window_hours`
    /// sets the due-within / reviewed-within buckets in SQL).
    /// Create (or update the description of) a tag key, returning its name.
    pub async fn create_tag_key(&self, name: &str, description: &str) -> Result<String> {
        let row = self
            .client
            .query_one("SELECT create_tag_key($1, $2)", &[&name, &description])
            .await?;
        Ok(row.get(0))
    }

    /// All tag keys, ordered by name.
    pub async fn list_tag_keys(&self) -> Result<Vec<TagKey>> {
        let rows = self
            .client
            .query("SELECT * FROM list_tag_keys()", &[])
            .await?;
        Ok(rows
            .iter()
            .map(|row| TagKey {
                name: row.get(0),
                description: row.get(1),
            })
            .collect())
    }

    /// Create a tag value under `key_name` if needed (idempotent),
    /// returning its id.
    pub async fn create_tag(&self, key_name: &str, name: &str) -> Result<Uuid> {
        let row = self
            .client
            .query_one("SELECT create_tag($1, $2)", &[&key_name, &name])
            .await?;
        Ok(row.get(0))
    }

    /// All tag values, ordered by key then name.
    pub async fn list_tags(&self) -> Result<Vec<Tag>> {
        let rows = self.client.query("SELECT * FROM list_tags()", &[]).await?;
        Ok(rows
            .iter()
            .map(|row| Tag {
                id: row.get(0),
                key_name: row.get(1),
                name: row.get(2),
            })
            .collect())
    }

    /// All (key, value) tags on one card, ordered by key then value.
    pub async fn list_card_tags(&self, card_id: Uuid) -> Result<Vec<CardTag>> {
        let rows = self
            .client
            .query("SELECT * FROM list_card_tags($1)", &[&card_id])
            .await?;
        Ok(rows
            .iter()
            .map(|row| CardTag {
                key_name: row.get(0),
                tag_name: row.get(1),
            })
            .collect())
    }

    /// Replace one card's values for one key (creating tag rows as
    /// needed); an empty slice clears that key only.
    pub async fn set_card_tags(
        &self,
        card_id: Uuid,
        key_name: &str,
        tag_names: &[String],
    ) -> Result<()> {
        self.client
            .execute(
                "SELECT set_card_tags($1, $2, $3)",
                &[&card_id, &key_name, &tag_names],
            )
            .await?;
        Ok(())
    }

    /// Add one tag value to a card under one key (idempotent).
    pub async fn add_card_tag(&self, card_id: Uuid, key_name: &str, tag_name: &str) -> Result<()> {
        self.client
            .execute(
                "SELECT add_card_tag($1, $2, $3)",
                &[&card_id, &key_name, &tag_name],
            )
            .await?;
        Ok(())
    }

    /// Remove one tag value from a card under one key (link only; the
    /// tag row itself stays).
    pub async fn remove_card_tag(
        &self,
        card_id: Uuid,
        key_name: &str,
        tag_name: &str,
    ) -> Result<()> {
        self.client
            .execute(
                "SELECT remove_card_tag($1, $2, $3)",
                &[&card_id, &key_name, &tag_name],
            )
            .await?;
        Ok(())
    }

    /// Expected reviews per day over the next `days` days for cards
    /// matching the study filter (prototype Good-path simulation with a
    /// lapse-repeat expectation; see the SQL function).
    pub async fn deck_workload_forecast(
        &self,
        deck_ids: &[Uuid],
        tag_filter: &JsonValue,
        profile: &str,
        days: i32,
    ) -> Result<Vec<DayForecast>> {
        let rows = self
            .client
            .query(
                "SELECT * FROM deck_workload_forecast($1, $2, $3, $4)",
                &[&deck_ids, &tag_filter, &profile, &days],
            )
            .await?;
        Ok(rows
            .iter()
            .map(|row| DayForecast {
                day_offset: row.get(0),
                expected_cards: row.get(1),
            })
            .collect())
    }

    /// Like [`deck_review_status`](Self::deck_review_status) but counting
    /// only cards matching the study filter (see
    /// [`next_due_card_filtered`](Self::next_due_card_filtered)).
    pub async fn deck_review_status_filtered(
        &self,
        deck_ids: &[Uuid],
        tag_filter: &JsonValue,
        profile: &str,
    ) -> Result<DeckReviewStatus> {
        let row = self
            .client
            .query_one(
                "SELECT * FROM deck_review_status_filtered($1, $2, $3)",
                &[&deck_ids, &tag_filter, &profile],
            )
            .await?;
        Ok(DeckReviewStatus {
            immediate_count: row.get(0),
            due_within_window_count: row.get(1),
            recently_reviewed_count: row.get(2),
            next_due_at: row.get(3),
        })
    }

    pub async fn deck_review_status(
        &self,
        deck_id: Uuid,
        profile: &str,
    ) -> Result<DeckReviewStatus> {
        let row = self
            .client
            .query_one(
                "SELECT * FROM deck_review_status($1, $2)",
                &[&deck_id, &profile],
            )
            .await?;
        Ok(DeckReviewStatus {
            immediate_count: row.get(0),
            due_within_window_count: row.get(1),
            recently_reviewed_count: row.get(2),
            next_due_at: row.get(3),
        })
    }
}
