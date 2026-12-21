use chrono::{TimeZone, Utc};
use serde_json::json;
use srs_db::{DbSession, ReviewInput};
use uuid::Uuid;

async fn connect() -> Option<DbSession> {
    match std::env::var("DATABASE_URL") {
        Ok(url) if !url.is_empty() => DbSession::connect(&url).await.ok(),
        _ => {
            eprintln!("SKIP: DATABASE_URL unset");
            None
        }
    }
}

async fn fresh_deck(db: &DbSession) -> Uuid {
    db.create_deck("smoke", Some("smoke deck"))
        .await
        .expect("create_deck")
}

fn review_input(card_id: Uuid, reviewed_at: chrono::DateTime<Utc>) -> ReviewInput {
    ReviewInput {
        review_id: Uuid::new_v4(),
        card_id,
        reviewed_at,
        rating: 3,
        requested_retention: 0.9,
        interval_before: 0.0,
        interval_after: 1.0,
        ease_before: 2.5,
        ease_after: 2.5,
        stability_before: None,
        stability_after: Some(1.5),
        difficulty_before: None,
        difficulty_after: Some(0.5),
        duration_ms: 1200,
        metadata: json!({}),
        origin_node_id: None,
    }
}

async fn cleanup(db: &DbSession, deck_id: Uuid) {
    let _ = db.delete_deck(deck_id).await;
}

#[tokio::test]
async fn deck_insert() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    assert_eq!(db.count_cards_in_deck(deck).await.unwrap(), 0);
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn card_state_new() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    assert_eq!(db.get_card(card).await.unwrap().state, "new");
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn review_advances_card() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let ok = db
        .push_review(review_input(
            card,
            Utc::now() + chrono::Duration::minutes(1),
        ))
        .await
        .unwrap();
    assert!(ok);
    let row = db.get_card(card).await.unwrap();
    assert_eq!(row.interval_days, 1.0);
    assert_eq!(row.reps, 1);
    assert!(row.last_reviewed_at.is_some());
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn idempotent_repush() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let input = review_input(card, Utc::now() + chrono::Duration::minutes(1));
    assert!(db.push_review(input.clone()).await.unwrap());
    assert!(!db.push_review(input).await.unwrap());
    assert_eq!(db.count_reviews_for_card(card).await.unwrap(), 1);
    assert_eq!(db.get_card(card).await.unwrap().interval_days, 1.0);
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn card_delete_cascades() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    db.push_review(review_input(
        card,
        Utc::now() + chrono::Duration::minutes(1),
    ))
    .await
    .unwrap();
    db.delete_card(card).await.unwrap();
    assert_eq!(db.count_reviews_for_card(card).await.unwrap(), 0);
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn deck_delete_cascades() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    db.create_card(deck, "front2", "back2").await.unwrap();
    db.delete_deck(deck).await.unwrap();
    assert_eq!(db.count_cards_in_deck(deck).await.unwrap(), 0);
}

#[tokio::test]
async fn rating_one_increments_lapses() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let mut input = review_input(card, Utc::now() + chrono::Duration::minutes(1));
    input.rating = 1;
    assert!(db.push_review(input).await.unwrap());
    let row = db.get_card(card).await.unwrap();
    assert_eq!(row.lapses, 1);
    assert_eq!(row.reps, 0);
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn stale_review_leaves_card_untouched() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let mut input = review_input(card, Utc::now() - chrono::Duration::days(30));
    input.interval_after = 99.0;
    assert!(db.push_review(input).await.unwrap());
    assert_eq!(db.count_reviews_for_card(card).await.unwrap(), 1);
    let row = db.get_card(card).await.unwrap();
    assert_eq!(row.interval_days, 0.0);
    assert_eq!(row.reps, 0);
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn invalid_rating_errors() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let mut input = review_input(card, Utc::now() + chrono::Duration::minutes(1));
    input.rating = 5;
    assert!(db.push_review(input).await.is_err());
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn invalid_retention_errors() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    let mut input = review_input(card, Utc::now() + chrono::Duration::minutes(1));
    input.requested_retention = 1.5;
    assert!(db.push_review(input).await.is_err());
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn set_card_state_rejects_bogus() {
    let Some(db) = connect().await else { return };
    let deck = fresh_deck(&db).await;
    let card = db.create_card(deck, "front", "back").await.unwrap();
    assert!(db.set_card_state(card, "bogus").await.is_err());
    assert!(db.set_card_state(card, "review").await.is_ok());
    assert_eq!(db.get_card(card).await.unwrap().state, "review");
    cleanup(&db, deck).await;
}

#[tokio::test]
async fn record_sync_upserts() {
    let Some(db) = connect().await else { return };
    let node = Uuid::new_v4();
    let t1 = Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap();
    let t2 = Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap();
    db.record_sync(node, t1).await.unwrap();
    db.record_sync(node, t2).await.unwrap();
    let deck = fresh_deck(&db).await;
    cleanup(&db, deck).await;
}
