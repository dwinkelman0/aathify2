-- Flyway V1 baseline — PostgreSQL dialect
-- Anki-like spaced repetition skeleton schema.
-- SM-2/FSRS fields are intentionally minimal; elaborate as needed.
--
-- TODOs for future migrations:
--   TODO: FSRS stability/difficulty (stability DOUBLE PRECISION, difficulty DOUBLE PRECISION)
--   TODO: card templates / note types (note_types, templates, fields)
--   TODO: media attachments (media table + card_media join)
--   TODO: deck options / presets (deck_options, scheduling params)
--   TODO: suspended/buried flags, queue/priority tuning
--
-- Notes:
--   Uses UUID PRIMARY KEY DEFAULT gen_random_uuid() keys (PostgreSQL 13+ built-in).
--   UUIDs chosen for offline/replicated writes: globally unique IDs allow
--   independent inserts on replicas or offline clients without coordination.
--   Types: UUID PKs/FKs, TIMESTAMPTZ timestamps, TEXT content.
--   Idempotent guards used where cheap (CREATE TABLE / INDEX IF NOT EXISTS).

-- ---------------------------------------------------------------------------
-- updated_at trigger helper
-- ---------------------------------------------------------------------------
-- Causal-timestamp aware: respects explicit updated_at values so offline
-- replay can preserve original review timestamps instead of overwriting
-- them with NOW(). Only stamps NOW() when the writer left updated_at
-- untouched (i.e. NEW matches OLD); explicit bumps pass through.
CREATE OR REPLACE FUNCTION set_updated_at()
RETURNS TRIGGER AS $$
BEGIN
  IF NEW.updated_at IS NOT DISTINCT FROM OLD.updated_at THEN
    NEW.updated_at = NOW();
  END IF;
  RETURN NEW;
END;
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- decks
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS decks (
  id          UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
  name        TEXT        NOT NULL,
  description TEXT        NOT NULL DEFAULT '',
  created_at  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at  TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

DROP TRIGGER IF EXISTS trg_decks_updated_at ON decks;
CREATE TRIGGER trg_decks_updated_at
  BEFORE UPDATE ON decks
  FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- ---------------------------------------------------------------------------
-- cards — one reviewable item belonging to a deck
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS cards (
  id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
  deck_id         UUID        NOT NULL REFERENCES decks (id) ON DELETE CASCADE,
  front           TEXT        NOT NULL,  -- TODO: migrate to note/template fields later
  back            TEXT        NOT NULL,  -- TODO: migrate to note/template fields later
  state           TEXT        NOT NULL DEFAULT 'new'
    CHECK (state IN ('new', 'learning', 'review', 'relearning')),
  due_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  interval_days   DOUBLE PRECISION NOT NULL DEFAULT 0,   -- current interval in days
  ease_factor     DOUBLE PRECISION NOT NULL DEFAULT 2.5, -- SM-2 ease; TODO: FSRS stability/difficulty
  reps            INTEGER     NOT NULL DEFAULT 0,         -- successful review count
  lapses          INTEGER     NOT NULL DEFAULT 0,         -- again-count
  last_reviewed_at TIMESTAMPTZ,
  created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

DROP TRIGGER IF EXISTS trg_cards_updated_at ON cards;
CREATE TRIGGER trg_cards_updated_at
  BEFORE UPDATE ON cards
  FOR EACH ROW EXECUTE FUNCTION set_updated_at();

CREATE INDEX IF NOT EXISTS idx_cards_deck_id ON cards (deck_id);
CREATE INDEX IF NOT EXISTS idx_cards_due_at ON cards (due_at);
CREATE INDEX IF NOT EXISTS idx_cards_state ON cards (state);
CREATE INDEX IF NOT EXISTS idx_cards_deck_due ON cards (deck_id, due_at);

-- ---------------------------------------------------------------------------
-- reviews (review_log) — append-only history of rating events
-- rating: 1 = again, 2 = hard, 3 = good, 4 = easy
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS reviews (
  id              UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
  card_id         UUID        NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
  reviewed_at     TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  rating          SMALLINT    NOT NULL CHECK (rating BETWEEN 1 AND 4),
  interval_before DOUBLE PRECISION NOT NULL DEFAULT 0,
  interval_after  DOUBLE PRECISION NOT NULL DEFAULT 0,
  ease_before     DOUBLE PRECISION NOT NULL DEFAULT 2.5,
  ease_after      DOUBLE PRECISION NOT NULL DEFAULT 2.5,
  duration_ms     INTEGER     NOT NULL DEFAULT 0 CHECK (duration_ms >= 0),
  created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_reviews_card_id ON reviews (card_id);
CREATE INDEX IF NOT EXISTS idx_reviews_reviewed_at ON reviews (reviewed_at);
CREATE INDEX IF NOT EXISTS idx_reviews_card_reviewed ON reviews (card_id, reviewed_at);

-- ---------------------------------------------------------------------------
-- tags + card_tags — minimal extensibility example
-- ---------------------------------------------------------------------------
CREATE TABLE IF NOT EXISTS tags (
  id         UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
  name       TEXT        NOT NULL UNIQUE,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS card_tags (
  card_id UUID NOT NULL REFERENCES cards (id) ON DELETE CASCADE,
  tag_id  UUID NOT NULL REFERENCES tags (id) ON DELETE CASCADE,
  PRIMARY KEY (card_id, tag_id)
);

CREATE INDEX IF NOT EXISTS idx_card_tags_tag_id ON card_tags (tag_id);

-- ---------------------------------------------------------------------------
-- offline sync support — source-of-truth flag, push readiness, FSRS fields,
-- causal timestamps (see set_updated_at above), atomic review apply
-- ---------------------------------------------------------------------------

-- Source-of-truth flag: single-row intent — the app inserts exactly one row
-- per database (phone/local database: is_source_of_truth = FALSE;
-- central/remote database: is_source_of_truth = TRUE).
-- last_sync_at on the LOCAL tracks its last successful sync.
CREATE TABLE IF NOT EXISTS db_identity (
  node_id            UUID        PRIMARY KEY DEFAULT gen_random_uuid(),
  is_source_of_truth BOOLEAN     NOT NULL DEFAULT FALSE,
  last_sync_at       TIMESTAMPTZ,
  created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

DROP TRIGGER IF EXISTS trg_db_identity_updated_at ON db_identity;
CREATE TRIGGER trg_db_identity_updated_at
  BEFORE UPDATE ON db_identity
  FOR EACH ROW EXECUTE FUNCTION set_updated_at();

-- Remote sync tracking: maintained only on the source-of-truth remote,
-- one row per local node_id recording that replica's last successful sync.
CREATE TABLE IF NOT EXISTS replica_sync_state (
  local_node_id            UUID        PRIMARY KEY,
  last_successful_sync_at  TIMESTAMPTZ NOT NULL,
  updated_at               TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

-- ---------------------------------------------------------------------------
-- Push readiness: decks/cards/reviews already carry created_at; add
-- origin_node_id (which local node created the row) plus created_at indexes.
-- Push predicate example:
--   WHERE created_at > (SELECT last_sync_at FROM db_identity LIMIT 1)
-- TODO: push predicate refinement (tombstones for deletes, per-table cursors).
-- ---------------------------------------------------------------------------
ALTER TABLE decks   ADD COLUMN IF NOT EXISTS origin_node_id UUID;
ALTER TABLE cards   ADD COLUMN IF NOT EXISTS origin_node_id UUID;
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS origin_node_id UUID;

CREATE INDEX IF NOT EXISTS idx_decks_created_at   ON decks (created_at);
CREATE INDEX IF NOT EXISTS idx_cards_created_at   ON cards (created_at);
CREATE INDEX IF NOT EXISTS idx_reviews_created_at ON reviews (created_at);

-- ---------------------------------------------------------------------------
-- Cards FSRS fields (nullable; computed client-side).
-- TODO: elaborate FSRS scheduling (constraints, defaults, backfill).
-- ---------------------------------------------------------------------------
ALTER TABLE cards ADD COLUMN IF NOT EXISTS stability   DOUBLE PRECISION;
ALTER TABLE cards ADD COLUMN IF NOT EXISTS difficulty  DOUBLE PRECISION;

-- ---------------------------------------------------------------------------
-- Reviews carry scheduling inputs; DB assumes no scheduling constants.
-- requested_retention has NO 0.9 default baked in: the caller must pass it
-- (e.g. 0.9); CHECK enforces a valid probability (0, 1).
-- stability/difficulty before/after are nullable snapshots around the review.
-- metadata is free-form client payload (schema version, client info, ...).
-- Idempotency: reviews use client-generated UUID PKs; pushes retry with the
-- same id via ON CONFLICT DO NOTHING (see apply_review_push).
-- ---------------------------------------------------------------------------
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS requested_retention DOUBLE PRECISION;
-- Backfill guard for pre-existing rows, then enforce NOT NULL + range CHECK.
UPDATE reviews SET requested_retention = 0.9 WHERE requested_retention IS NULL;
ALTER TABLE reviews ALTER COLUMN requested_retention SET NOT NULL;
DO $$
BEGIN
  IF NOT EXISTS (
    SELECT 1 FROM pg_constraint WHERE conname = 'chk_reviews_requested_retention'
  ) THEN
    ALTER TABLE reviews
      ADD CONSTRAINT chk_reviews_requested_retention
      CHECK (requested_retention > 0 AND requested_retention < 1);
  END IF;
END
$$;

ALTER TABLE reviews ADD COLUMN IF NOT EXISTS stability_before   DOUBLE PRECISION;
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS stability_after    DOUBLE PRECISION;
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS difficulty_before  DOUBLE PRECISION;
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS difficulty_after   DOUBLE PRECISION;
ALTER TABLE reviews ADD COLUMN IF NOT EXISTS metadata JSONB NOT NULL DEFAULT '{}';

-- ---------------------------------------------------------------------------
-- Atomic apply function for pushed reviews.
--
-- Newness + timestamp rule: a pushed review is atomic in one transaction —
-- the card row is locked FOR UPDATE, the review row is inserted with
-- ON CONFLICT DO NOTHING (a retry with the same client-generated id returns
-- FALSE = already applied), and the card snapshot is advanced only when the
-- pushed p_reviewed_at is newer than the card's current updated_at
-- (IF p_reviewed_at > card.updated_at THEN update ... ELSE leave the card
-- untouched as a stale replay). Returns TRUE when the review row was newly
-- inserted (card conditionally updated), FALSE when it already existed.
-- reps increments on p_rating > 1 (success); lapses increments on
-- p_rating = 1 (again). Timestamps are causal: card updated_at /
-- last_reviewed_at are set to p_reviewed_at, never NOW(), so offline replay
-- preserves the original event time.
-- ---------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION apply_review_push(
  p_review_id            UUID,
  p_card_id              UUID,
  p_reviewed_at          TIMESTAMPTZ,
  p_rating               SMALLINT,
  p_requested_retention  DOUBLE PRECISION,
  p_interval_before      DOUBLE PRECISION,
  p_interval_after       DOUBLE PRECISION,
  p_ease_before          DOUBLE PRECISION,
  p_ease_after           DOUBLE PRECISION,
  p_stability_before     DOUBLE PRECISION,
  p_stability_after      DOUBLE PRECISION,
  p_difficulty_before    DOUBLE PRECISION,
  p_difficulty_after     DOUBLE PRECISION,
  p_duration_ms          INTEGER,
  p_metadata             JSONB,
  p_origin_node_id       UUID
) RETURNS BOOLEAN AS $$
DECLARE
  v_rows          INTEGER;
  v_card_updated  TIMESTAMPTZ;
BEGIN
  -- Lock the card so concurrent pushes serialize on this card.
  SELECT updated_at INTO v_card_updated
    FROM cards WHERE id = p_card_id FOR UPDATE;

  -- Insert the review idempotently; a retry with the same id is a no-op.
  INSERT INTO reviews (
    id, card_id, reviewed_at, rating,
    interval_before, interval_after,
    ease_before, ease_after,
    requested_retention,
    stability_before, stability_after,
    difficulty_before, difficulty_after,
    duration_ms, metadata, origin_node_id
  )
  VALUES (
    p_review_id, p_card_id, p_reviewed_at, p_rating,
    p_interval_before, p_interval_after,
    p_ease_before, p_ease_after,
    p_requested_retention,
    p_stability_before, p_stability_after,
    p_difficulty_before, p_difficulty_after,
    p_duration_ms, COALESCE(p_metadata, '{}'), p_origin_node_id
  )
  ON CONFLICT (id) DO NOTHING;

  GET DIAGNOSTICS v_rows = ROW_COUNT;
  IF v_rows = 0 THEN
    -- Row already existed: duplicate push, nothing to do.
    RETURN FALSE;
  END IF;

  -- Advance the card snapshot only when the pushed event is newer than the
  -- card's current state; stale replays leave the card untouched.
  IF p_reviewed_at > v_card_updated THEN
    UPDATE cards SET
      interval_days    = p_interval_after,
      ease_factor      = p_ease_after,
      stability        = p_stability_after,
      difficulty       = p_difficulty_after,
      reps             = reps + CASE WHEN p_rating > 1 THEN 1 ELSE 0 END,
      lapses           = lapses + CASE WHEN p_rating = 1 THEN 1 ELSE 0 END,
      last_reviewed_at = p_reviewed_at,
      updated_at       = p_reviewed_at
    WHERE id = p_card_id;
  END IF;

  RETURN TRUE;
END;
$$ LANGUAGE plpgsql;

-- ---------------------------------------------------------------------------
-- Optional helper: record a successful sync.
-- Local usage:  call after a successful push/pull to stamp this database's
--   db_identity.last_sync_at (matches on node_id; single-row table so at most
--   one row matches).
-- Remote usage (source-of-truth only): upserts replica_sync_state for the
--   pushing local node so the remote remembers each replica's cursor.
-- Kept simple on purpose; callers pass explicit timestamps (causal time).
-- ---------------------------------------------------------------------------
CREATE OR REPLACE FUNCTION record_successful_sync(
  p_local_node_id UUID,
  p_sync_at       TIMESTAMPTZ
) RETURNS VOID AS $$
BEGIN
  -- Remote bookkeeping: one row per local node_id.
  INSERT INTO replica_sync_state (local_node_id, last_successful_sync_at, updated_at)
  VALUES (p_local_node_id, p_sync_at, p_sync_at)
  ON CONFLICT (local_node_id) DO UPDATE SET
    last_successful_sync_at = EXCLUDED.last_successful_sync_at,
    updated_at              = EXCLUDED.updated_at;

  -- Local bookkeeping: stamp this database's identity row when it belongs
  -- to the syncing node (no-op on databases whose node_id differs, e.g. the
  -- remote when p_local_node_id is the phone's id).
  UPDATE db_identity SET last_sync_at = p_sync_at WHERE node_id = p_local_node_id;
END;
$$ LANGUAGE plpgsql;
