use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use serde_json::Value as JsonValue;
use tokio_postgres::{Client, NoTls};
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

/// Due/total card counts plus the next future due time for one deck.
#[derive(Debug, PartialEq, Clone)]
pub struct DeckProgress {
    pub due_count: i64,
    pub total_count: i64,
    pub next_due_at: Option<DateTime<Utc>>,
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

    /// Execute a migration file's SQL text directly (no Flyway runtime).
    ///
    /// For the temp-database lifecycle in examples and tests: apply the
    /// `flyway/migrations/*.sql` files, in order, to a fresh database.
    pub async fn apply_migration_sql(&self, sql: &str) -> Result<()> {
        self.client.batch_execute(sql).await?;
        Ok(())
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
        Ok(row.map(|row| DueCard {
            id: row.get(0),
            deck_id: row.get(1),
            front: row.get(2),
            back: row.get(3),
            due_at: row.get(4),
            state: row.get(5),
            interval_days: row.get(6),
            ease_factor: row.get(7),
        }))
    }

    /// List all decks ordered by name.
    pub async fn list_decks(&self) -> Result<Vec<Deck>> {
        let rows = self
            .client
            .query("SELECT * FROM list_decks()", &[])
            .await?;
        Ok(rows
            .iter()
            .map(|row| Deck {
                id: row.get(0),
                name: row.get(1),
                description: row.get(2),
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
}

/// Validate a database name for [`create_database`]/[`drop_database`]:
/// 1..=63 chars from `[a-z0-9_]`, so it can be safely quoted as an identifier.
fn validate_database_name(name: &str) -> Result<()> {
    let is_valid = !name.is_empty()
        && name.len() <= 63
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if is_valid {
        Ok(())
    } else {
        Err(anyhow!(
            "invalid database name: expected 1..=63 chars from [a-z0-9_]"
        ))
    }
}

/// Replace the database path in a Postgres URL, keeping credentials and any
/// query string. Only the returned string carries credentials — callers must
/// never print or log it.
///
/// `postgres://user@localhost:5432/postgres?sslmode=disable` with `cards`
/// becomes `postgres://user@localhost:5432/cards?sslmode=disable`; a URL
/// without a path (`postgres://localhost:5432`) gains one.
pub fn replace_dbname(url: &str, name: &str) -> String {
    let (base, query) = match url.split_once('?') {
        Some((base, query)) => (base, format!("?{query}")),
        None => (url, String::new()),
    };
    let after_scheme = base.find("://").map_or(0, |idx| idx + 3);
    let replaced = match base[after_scheme..].find('/') {
        Some(idx) => format!("{}{}", &base[..after_scheme + idx + 1], name),
        None => format!("{base}/{name}"),
    };
    format!("{replaced}{query}")
}

/// Create a database over a raw admin connection, returning its connection URL.
///
/// `name` must satisfy `[a-z0-9_]{1,63}` (validated in Rust, then quoted).
/// The returned URL inherits the admin URL's credentials — never print it.
pub async fn create_database(admin_url: &str, name: &str) -> Result<String> {
    validate_database_name(name)?;
    let (client, connection) = tokio_postgres::connect(admin_url, NoTls).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("CREATE DATABASE \"{name}\""))
        .await?;
    Ok(replace_dbname(admin_url, name))
}

/// Drop a database over a raw admin connection (no error when it is absent).
///
/// `name` must satisfy `[a-z0-9_]{1,63}`. `WITH (FORCE)` terminates sessions
/// still attached to the database, so this is safe to call right after the
/// app's own connection to it closes.
pub async fn drop_database(admin_url: &str, name: &str) -> Result<()> {
    validate_database_name(name)?;
    let (client, connection) = tokio_postgres::connect(admin_url, NoTls).await?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    client
        .batch_execute(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replace_dbname_swaps_only_the_path() {
        assert_eq!(
            replace_dbname("postgres://user:pw@localhost:5432/postgres", "cards_1"),
            "postgres://user:pw@localhost:5432/cards_1"
        );
        assert_eq!(
            replace_dbname("postgres://localhost:5432", "cards"),
            "postgres://localhost:5432/cards"
        );
        assert_eq!(
            replace_dbname("postgres://u@h:5432/db?sslmode=disable", "x"),
            "postgres://u@h:5432/x?sslmode=disable"
        );
    }

    #[test]
    fn validate_database_name_accepts_only_sanitized_names() {
        assert!(validate_database_name("aathify_cards_123").is_ok());
        assert!(validate_database_name("").is_err());
        assert!(validate_database_name("Bad-Name").is_err());
        assert!(validate_database_name("cards; DROP TABLE decks").is_err());
        assert!(validate_database_name(&"a".repeat(64)).is_err());
    }
}
