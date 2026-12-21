//! Live integration test for the due/progress/list queries.
//!
//! Ignored by default (needs a live, migrated Postgres): run with
//! `cargo test -p srs-db --test due_progress -- --ignored` and
//! `TEST_DATABASE_URL` (or `DATABASE_URL`) set. The runtime env gate
//! below skips gracefully when the variable is unset.

use chrono::{Duration, Utc};
use serde_json::json;
use srs_db::{CardTag, DbSession, ReviewInput};
use uuid::Uuid;

async fn connect() -> Option<DbSession> {
    let url = std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .ok()
        .filter(|url| !url.is_empty());
    match url {
        Some(url) => DbSession::connect(&url).await.ok(),
        None => {
            eprintln!("SKIP: TEST_DATABASE_URL/DATABASE_URL unset");
            None
        }
    }
}

fn good_review(card_id: Uuid, reviewed_at: chrono::DateTime<Utc>) -> ReviewInput {
    ReviewInput {
        review_id: Uuid::new_v4(),
        card_id,
        reviewed_at,
        rating: 3,
        requested_retention: 0.9,
        interval_before: 0.0,
        interval_after: 3.0,
        ease_before: 2.5,
        ease_after: 2.5,
        stability_before: None,
        stability_after: Some(1.5),
        difficulty_before: None,
        difficulty_after: Some(0.5),
        duration_ms: 0,
        metadata: json!({}),
        origin_node_id: None,
    }
}

/// create deck/card -> next_due returns it -> progress due=1 ->
/// push_review (rating 3, interval_after 3) -> card no longer due and
/// next_due_at ~= reviewed_at + 3 days, from both deck_progress and
/// deck_review_status.
#[tokio::test]
#[ignore = "live Postgres required: set TEST_DATABASE_URL/DATABASE_URL and run with --ignored"]
async fn review_moves_due_and_updates_progress() {
    let Some(db) = connect().await else { return };

    let deck = db
        .create_deck(&format!("due-progress {}", Uuid::new_v4()), Some("live"))
        .await
        .expect("create_deck");
    let card = db
        .create_card(deck, "front", "back")
        .await
        .expect("create_card");

    // Fresh card is immediately due (due_at defaults to NOW()).
    let due = db.next_due_card(deck).await.expect("next_due_card");
    let due = due.expect("fresh card is due");
    assert_eq!(due.id, card);
    assert_eq!(due.deck_id, deck);
    assert_eq!(due.front, "front");
    assert_eq!(due.back, "back");
    assert_eq!(due.state, "new");
    assert!(
        due.due_at <= Utc::now(),
        "due card must be due now: {due:?}"
    );

    // One card total, one due, nothing scheduled into the future yet.
    let progress = db.deck_progress(deck).await.expect("deck_progress");
    assert_eq!(progress.due_count, 1);
    assert_eq!(progress.total_count, 1);
    assert_eq!(progress.next_due_at, None);

    // Status buckets before the review: the fresh card is due now, and
    // nothing has been reviewed yet.
    let status = db
        .deck_review_status(deck, "default")
        .await
        .expect("deck_review_status");
    assert!(
        status.immediate_count >= 1,
        "fresh card due now: {status:?}"
    );
    assert_eq!(
        status.recently_reviewed_count, 0,
        "nothing reviewed yet: {status:?}"
    );

    // list_decks includes the new deck.
    let decks = db.list_decks().await.expect("list_decks");
    assert!(decks
        .iter()
        .any(|d| d.id == deck && d.name.starts_with("due-progress")));

    // Grade it good with a 3-day interval: it must leave the due queue.
    let reviewed_at = Utc::now();
    let applied = db
        .push_review(good_review(card, reviewed_at))
        .await
        .expect("push_review");
    assert!(applied, "first push must be newly applied");

    // Workload forecast after the Good push (3-day interval): the card
    // is next due on day 3, counted once with the lapse-repeat
    // expectation 1/(1-0.15) ~= 1.176; the following Good step
    // (3 * 2.5 = 7.5d) lands beyond the 7-day horizon.
    let forecast = db
        .deck_workload_forecast(&[deck], &json!({}), "default", 7)
        .await
        .expect("deck_workload_forecast");
    assert_eq!(forecast.len(), 7, "{forecast:?}");
    let day3 = forecast[3].expected_cards;
    assert!(
        (day3 - 1.0 / 0.85).abs() < 0.01,
        "day 3 should carry one expected review (with repeats): {forecast:?}"
    );
    let max_expected = forecast
        .iter()
        .map(|day| day.expected_cards)
        .fold(0.0, f64::max);
    assert!(max_expected >= day3);

    let after = db
        .next_due_card(deck)
        .await
        .expect("next_due_card after push");
    assert!(
        after.is_none(),
        "graded card must not be due now: {after:?}"
    );

    let progress = db
        .deck_progress(deck)
        .await
        .expect("deck_progress after push");
    assert_eq!(progress.due_count, 0, "graded card left the due queue");
    assert_eq!(progress.total_count, 1);
    let next_due_at = progress
        .next_due_at
        .expect("graded card is scheduled into the future");
    let expected = reviewed_at + Duration::days(3);
    let drift = (next_due_at - expected).num_milliseconds().abs();
    assert!(
        drift < 1000,
        "next_due_at should be ~reviewed_at + 3d: {next_due_at:?} vs {expected:?}"
    );

    // The graded card left the due-now bucket, its 3-day interval is beyond
    // the 6-hour window, and it was just reviewed.
    let status = db
        .deck_review_status(deck, "default")
        .await
        .expect("deck_review_status after push");
    assert_eq!(
        status.immediate_count, 0,
        "graded card left the due-now bucket: {status:?}"
    );
    assert_eq!(
        status.due_within_window_count, 0,
        "3-day interval is beyond the 6h window: {status:?}"
    );
    assert!(
        status.recently_reviewed_count >= 1,
        "graded card was just reviewed: {status:?}"
    );
    // The status read carries the same next due time the progress read
    // reported: ~reviewed_at + 3d.
    let status_next_due_at = status
        .next_due_at
        .expect("graded card is the deck's next future due");
    let status_drift = (status_next_due_at - expected).num_milliseconds().abs();
    assert!(
        status_drift < 1000,
        "status next_due_at should be ~reviewed_at + 3d: {status_next_due_at:?} vs {expected:?}"
    );

    db.delete_deck(deck).await.expect("cleanup delete_deck");
}

/// plan_review: a fresh card (interval 0, schema-default ease 2.5) plans
/// Again at ~1 minute (1/1440 days, V5__review_timing.sql) and Good at
/// 3.0 days; after that
/// review is pushed, the updated card plans Easy at ~3 * 2.5 * 1.3 = 9.75
/// days with ease 2.65.
#[tokio::test]
#[ignore = "live Postgres required: set TEST_DATABASE_URL/DATABASE_URL and run with --ignored"]
async fn plan_review_advances_from_the_card_state() {
    let Some(db) = connect().await else { return };

    let deck = db
        .create_deck(&format!("plan-review {}", Uuid::new_v4()), Some("live"))
        .await
        .expect("create_deck");
    let card = db
        .create_card(deck, "front", "back")
        .await
        .expect("create_card");

    // Fresh card Again (V5__review_timing.sql): state='new', reps=0 ->
    // ~1 minute (1/1440
    // days), not the 0.01-day lapse step. plan_review is read-only, so
    // this does not consume the card.
    let again = db
        .plan_review(card, 1, "default")
        .await
        .expect("plan_review again");
    assert!(
        again.interval_after > 0.0 && again.interval_after < 0.001,
        "fresh Again should plan under a thousandth of a day: {again:?}"
    );
    assert!(
        (again.interval_after - 1.0 / 1440.0).abs() < 1e-9,
        "fresh Again should plan ~1 minute: {again:?}"
    );

    // Fresh card: interval_days 0, ease_factor default 2.5 -> Good plans a
    // first 3-day step and leaves the ease alone.
    let good = db
        .plan_review(card, 3, "default")
        .await
        .expect("plan_review good");
    assert_eq!(good.interval_after, 3.0);
    assert_eq!(good.ease_after, 2.5);

    // The same fresh card under the Anki-calibrated profile (read-only
    // plans, so the card is still fresh): graduating Good is 1 day,
    // Easy-from-learning is 4 days, Hard drops the ease by 0.15 and
    // plans the ~6m fresh Hard step (the growth floor does not apply
    // to fresh cards), and the first Again step is 1 minute.
    let anki_good = db
        .plan_review(card, 3, "anki")
        .await
        .expect("plan_review anki good");
    assert_eq!(anki_good.interval_after, 1.0);
    let anki_easy = db
        .plan_review(card, 4, "anki")
        .await
        .expect("plan_review anki easy");
    assert_eq!(anki_easy.interval_after, 4.0);
    let anki_hard = db
        .plan_review(card, 2, "anki")
        .await
        .expect("plan_review anki hard");
    assert!(
        (anki_hard.ease_after - 2.35).abs() < 1e-9,
        "anki Hard ease should be ~2.5 - 0.15: {anki_hard:?}"
    );
    assert_eq!(anki_hard.interval_after, 6.0 / 1440.0);
    let anki_again = db
        .plan_review(card, 1, "anki")
        .await
        .expect("plan_review anki again");
    assert!(
        (anki_again.interval_after - 1.0 / 1440.0).abs() < 1e-9,
        "anki fresh Again should plan ~1 minute: {anki_again:?}"
    );

    // Push the planned Good review so the card snapshot advances.
    let applied = db
        .push_review(ReviewInput {
            review_id: Uuid::new_v4(),
            card_id: card,
            reviewed_at: Utc::now(),
            rating: 3,
            requested_retention: 0.9,
            interval_before: 0.0,
            interval_after: good.interval_after,
            ease_before: 2.5,
            ease_after: good.ease_after,
            stability_before: None,
            stability_after: None,
            difficulty_before: None,
            difficulty_after: None,
            duration_ms: 1_500,
            metadata: json!({ "source": "due_progress" }),
            origin_node_id: None,
        })
        .await
        .expect("push_review");
    assert!(applied, "first push must be newly applied");

    // From the updated card (interval 3, ease 2.5), Easy plans
    // 3 * 2.5 * 1.3 days and eases up by 0.15.
    let easy = db
        .plan_review(card, 4, "default")
        .await
        .expect("plan_review easy");
    assert!(
        (easy.interval_after - 9.75).abs() < 1e-9,
        "Easy interval should be ~3 * 2.5 * 1.3: {easy:?}"
    );
    assert!(
        (easy.ease_after - 2.65).abs() < 1e-9,
        "Easy ease should be ~2.5 + 0.15: {easy:?}"
    );

    db.delete_deck(deck).await.expect("cleanup delete_deck");
}

/// Dynamic tag axes: set replaces one key's values (multiple per key),
/// clearing a key leaves other keys, add is idempotent, and the same
/// value under a different key is a distinct tag row.
#[tokio::test]
#[ignore = "live Postgres required: set TEST_DATABASE_URL/DATABASE_URL and run with --ignored"]
async fn card_tags_set_clear_and_add_idempotent() {
    let Some(db) = connect().await else { return };

    let deck = db
        .create_deck(&format!("tags {}", Uuid::new_v4()), Some("live"))
        .await
        .expect("create_deck");
    let card = db
        .create_card(deck, "father", "appā")
        .await
        .expect("create_card");

    db.set_card_tags(
        card,
        "part_of_speech",
        &["noun".to_string(), "phrase".to_string()],
    )
    .await
    .expect("set part_of_speech");
    db.set_card_tags(card, "usage", &["informal".to_string()])
        .await
        .expect("set usage");

    let tags = db.list_card_tags(card).await.expect("list_card_tags");
    assert_eq!(
        tags,
        vec![
            CardTag {
                key_name: "part_of_speech".to_string(),
                tag_name: "noun".to_string(),
            },
            CardTag {
                key_name: "part_of_speech".to_string(),
                tag_name: "phrase".to_string(),
            },
            CardTag {
                key_name: "usage".to_string(),
                tag_name: "informal".to_string(),
            },
        ]
    );

    // Clearing one key leaves the other key's values alone.
    db.set_card_tags(card, "part_of_speech", &[])
        .await
        .expect("clear part_of_speech");
    let tags = db.list_card_tags(card).await.expect("list after clear");
    assert_eq!(
        tags,
        vec![CardTag {
            key_name: "usage".to_string(),
            tag_name: "informal".to_string(),
        }]
    );

    // Duplicate adds are idempotent (one link, no error).
    db.add_card_tag(card, "usage", "informal")
        .await
        .expect("add duplicate 1");
    db.add_card_tag(card, "usage", "informal")
        .await
        .expect("add duplicate 2");
    assert_eq!(db.list_card_tags(card).await.expect("list").len(), 1);

    db.remove_card_tag(card, "usage", "informal")
        .await
        .expect("remove usage");
    assert!(db.list_card_tags(card).await.expect("list").is_empty());

    // Values are key-scoped: `noun` under `usage` is its own tag row,
    // which the old global UNIQUE(name) would have rejected.
    db.create_tag("usage", "noun")
        .await
        .expect("create_tag same value other key");

    // Unknown keys are rejected by the FK.
    assert!(db.add_card_tag(card, "no_such_key", "x").await.is_err());

    db.delete_deck(deck).await.expect("cleanup delete_deck");
}

/// Filtered study queue: OR within a tag key, AND across keys, empty
/// filter / empty deck list unrestricted; filtered status counts only
/// matching due cards.
#[tokio::test]
#[ignore = "live Postgres required: set TEST_DATABASE_URL/DATABASE_URL and run with --ignored"]
async fn filtered_next_due_and_status_honour_tag_filter() {
    let Some(db) = connect().await else { return };

    let deck = db
        .create_deck(&format!("filtered {}", Uuid::new_v4()), Some("live"))
        .await
        .expect("create_deck");
    // Created in due order (due_at = statement time): noun+informal
    // earliest, verb+informal next, noun+formal latest.
    let noun_informal = db
        .create_card(deck, "noun-informal", "x")
        .await
        .expect("create noun-informal");
    let verb_informal = db
        .create_card(deck, "verb-informal", "x")
        .await
        .expect("create verb-informal");
    let noun_formal = db
        .create_card(deck, "noun-formal", "x")
        .await
        .expect("create noun-formal");
    for (card, pos, usage) in [
        (noun_informal, "noun", "informal"),
        (verb_informal, "verb", "informal"),
        (noun_formal, "noun", "formal"),
    ] {
        db.set_card_tags(card, "part_of_speech", &[pos.to_string()])
            .await
            .expect("set pos");
        db.set_card_tags(card, "usage", &[usage.to_string()])
            .await
            .expect("set usage");
    }

    let next = |filter: serde_json::Value| {
        let db = &db;
        async move {
            db.next_due_card_filtered(&[deck], &filter)
                .await
                .expect("next_due_card_filtered")
                .expect("a card is due")
                .id
        }
    };

    // OR within a key: either noun card matches; earliest wins.
    assert_eq!(
        next(json!({ "part_of_speech": ["noun"] })).await,
        noun_informal
    );
    // AND across keys: only the formal noun card matches both.
    assert_eq!(
        next(json!({ "part_of_speech": ["noun"], "usage": ["formal"] })).await,
        noun_formal
    );
    assert_eq!(
        next(json!({ "part_of_speech": ["verb"] })).await,
        verb_informal
    );
    // Empty filter and empty deck list are unrestricted.
    assert_eq!(next(json!({})).await, noun_informal);
    let any_deck = db
        .next_due_card_filtered(&[], &json!({ "usage": ["formal"] }))
        .await
        .expect("next any deck")
        .expect("formal card due");
    assert_eq!(any_deck.id, noun_formal);

    let status = db
        .deck_review_status_filtered(&[deck], &json!({ "part_of_speech": ["noun"] }), "default")
        .await
        .expect("deck_review_status_filtered");
    assert_eq!(
        status.immediate_count, 2,
        "only the two noun cards: {status:?}"
    );

    db.delete_deck(deck).await.expect("cleanup delete_deck");
}
