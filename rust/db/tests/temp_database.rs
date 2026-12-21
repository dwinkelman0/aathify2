//! Live integration test for the temp-database lifecycle the card_review
//! example uses: create a database over an admin connection, apply the
//! Flyway migrations, seed a deck, read the due queue, and drop it again.
//!
//! Ignored by default (needs a live Postgres): run with
//! `cargo test -p srs-db --test temp_database -- --ignored` and
//! `TEST_DATABASE_URL` (or `DATABASE_URL`) set. The URL is never printed.

use std::path::PathBuf;

use anyhow::{anyhow, Result};
use srs_db::{create_database, drop_database, replace_dbname, DbSession, DueCard};
use uuid::Uuid;

/// Test/user URL when set, or `DATABASE_URL` as a fallback (never printed).
fn database_url() -> Option<String> {
    std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .ok()
        .filter(|url| !url.is_empty())
}

/// Admin URL derived from the test URL by swapping its path for `postgres`.
fn admin_url() -> Option<String> {
    database_url().map(|url| replace_dbname(&url, "postgres"))
}

/// Locate `flyway/migrations` in the working directory or ancestors.
fn find_migrations_dir() -> Option<PathBuf> {
    let mut dir = std::env::current_dir().ok()?;
    for _ in 0..=4 {
        let candidate = dir.join("flyway").join("migrations");
        if candidate.is_dir() {
            return Some(candidate);
        }
        dir = dir.parent()?.to_path_buf();
    }
    None
}

/// Flyway migration files (`flyway/migrations/*.sql`), sorted by filename so
/// future migrations apply automatically.
fn sorted_migrations() -> Option<Vec<PathBuf>> {
    let dir = find_migrations_dir()?;
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.to_string_lossy().ends_with(".sql"))
        .collect();
    files.sort();
    Some(files)
}

/// Connect, apply migrations, seed one card, and fetch it from the due queue.
/// Folds errors into `Result` so the caller can drop the database first.
async fn seed_due_card(temp_url: &str) -> Result<(Uuid, Option<DueCard>)> {
    let db = DbSession::connect(temp_url).await?;
    let migrations = sorted_migrations().ok_or_else(|| anyhow!("missing flyway/migrations"))?;
    for path in migrations {
        let sql = std::fs::read_to_string(&path)?;
        db.apply_migration_sql(&sql).await?;
    }
    let deck = db.create_deck("lifecycle", None).await?;
    let card = db.create_card(deck, "front", "back").await?;
    let due = db.next_due_card(deck).await?;
    Ok((card, due))
}

/// create_database -> migrate -> seed -> next_due_card -> drop_database.
#[tokio::test]
#[ignore = "live Postgres required: set TEST_DATABASE_URL/DATABASE_URL and run with --ignored"]
async fn temp_database_lifecycle_seeds_and_drops() {
    let Some(admin) = admin_url() else {
        eprintln!("SKIP: TEST_DATABASE_URL/DATABASE_URL unset");
        return;
    };
    let name = format!("srs_db_lifecycle_{}", Uuid::new_v4().to_simple());
    let temp_url = create_database(&admin, &name)
        .await
        .expect("create_database");
    let seeded = seed_due_card(&temp_url).await;
    drop_database(&admin, &name)
        .await
        .expect("drop_database (created above)");
    let (card, due) = seeded.expect("seed the temp database");
    let due = due.expect("seeded card is due");
    assert_eq!(due.id, card);
    assert_eq!((due.front.as_str(), due.back.as_str()), ("front", "back"));
    assert_eq!(due.state, "new");
    assert_eq!((due.interval_days, due.ease_factor), (0.0, 2.5));
}
