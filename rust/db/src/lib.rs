use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use tokio_postgres::{Client, NoTls};
use uuid::Uuid;

const VALID_STATES: [&str; 4] = ["new", "learning", "review", "relearning"];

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
            .query_one(
                "INSERT INTO decks (name, description) VALUES ($1, $2) RETURNING id",
                &[&name, &description],
            )
            .await?;
        Ok(row.get(0))
    }

    /// Rename a deck.
    pub async fn rename_deck(&self, id: Uuid, name: &str) -> Result<()> {
        self.client
            .execute("UPDATE decks SET name = $1 WHERE id = $2", &[&name, &id])
            .await?;
        Ok(())
    }

    /// Delete a deck (cascades to cards).
    pub async fn delete_deck(&self, id: Uuid) -> Result<()> {
        self.client
            .execute("DELETE FROM decks WHERE id = $1", &[&id])
            .await?;
        Ok(())
    }

    /// Insert a card in `new` state, returning its id.
    pub async fn create_card(&self, deck_id: Uuid, front: &str, back: &str) -> Result<Uuid> {
        let row = self
            .client
            .query_one(
                "INSERT INTO cards (deck_id, front, back) VALUES ($1, $2, $3) RETURNING id",
                &[&deck_id, &front, &back],
            )
            .await?;
        Ok(row.get(0))
    }

    /// Replace a card's front/back text.
    pub async fn update_card_content(&self, id: Uuid, front: &str, back: &str) -> Result<()> {
        self.client
            .execute(
                "UPDATE cards SET front = $1, back = $2 WHERE id = $3",
                &[&front, &back, &id],
            )
            .await?;
        Ok(())
    }

    /// Set a card's scheduling state (validated client-side).
    pub async fn set_card_state(&self, id: Uuid, state: &str) -> Result<()> {
        if !VALID_STATES.contains(&state) {
            return Err(anyhow!("invalid card state: {state}"));
        }
        self.client
            .execute("UPDATE cards SET state = $1 WHERE id = $2", &[&state, &id])
            .await?;
        Ok(())
    }

    /// Delete a card (cascades to reviews).
    pub async fn delete_card(&self, id: Uuid) -> Result<()> {
        self.client
            .execute("DELETE FROM cards WHERE id = $1", &[&id])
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
            .query_one(
                "SELECT id, deck_id, state, interval_days, reps, lapses, last_reviewed_at, stability, difficulty FROM cards WHERE id = $1",
                &[&id],
            )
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
            .query_one("SELECT count(*) FROM reviews WHERE card_id = $1", &[&id])
            .await?;
        Ok(row.get(0))
    }

    /// Count cards in one deck.
    pub async fn count_cards_in_deck(&self, deck_id: Uuid) -> Result<i64> {
        let row = self
            .client
            .query_one("SELECT count(*) FROM cards WHERE deck_id = $1", &[&deck_id])
            .await?;
        Ok(row.get(0))
    }
}
