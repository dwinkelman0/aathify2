-- Flyway V3 — database API functions for every srs_db operation.
--
-- Why: per project policy (AGENTS.md), ALL database logic — reads included —
-- lives inside the database. Rust DbSession methods become thin calls that
-- bind parameters and map result rows; every WHERE/ORDER BY/LIMIT/aggregate
-- moves into a function defined
-- here, so future migrations extend the database API without Rust changes.
--
-- Semantics are copied verbatim from the Rust-side SQL each function
-- replaces. In the table-returning
-- functions the table is aliased (c/d) and every column reference qualified,
-- so RETURNS TABLE output-column names can never shadow real table columns.

-- decks: write operations
-- NULL description (Rust None) coalesces to '' to satisfy decks.description NOT NULL (DEFAULT never fires on an explicit NULL).
CREATE OR REPLACE FUNCTION create_deck(
  p_name        TEXT,
  p_description TEXT
) RETURNS UUID AS $$
  INSERT INTO decks (name, description) VALUES (p_name, COALESCE(p_description, '')) RETURNING id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION rename_deck(
  p_id   UUID,
  p_name TEXT
) RETURNS VOID AS $$
  UPDATE decks SET name = p_name WHERE id = p_id;
$$ LANGUAGE SQL;

-- Deck description edits (AI update_deck_description tool + human picker form).
CREATE OR REPLACE FUNCTION update_deck_description(
  p_deck_id    UUID,
  p_description TEXT
) RETURNS VOID AS $$
  UPDATE decks SET description = p_description WHERE id = p_deck_id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION delete_deck(p_id UUID)
RETURNS VOID AS $$
  DELETE FROM decks WHERE id = p_id;
$$ LANGUAGE SQL;

-- cards: write operations
-- New cards start in state 'new' (cards.state DEFAULT); the table's CHECK
-- constraint is the single source of truth for valid states.
CREATE OR REPLACE FUNCTION create_card(
  p_deck_id UUID,
  p_front   TEXT,
  p_back    TEXT
) RETURNS UUID AS $$
  INSERT INTO cards (deck_id, front, back) VALUES (p_deck_id, p_front, p_back) RETURNING id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION update_card_content(
  p_id    UUID,
  p_front TEXT,
  p_back  TEXT
) RETURNS VOID AS $$
  UPDATE cards SET front = p_front, back = p_back WHERE id = p_id;
$$ LANGUAGE SQL;

-- Invalid states are rejected by the cards.state CHECK constraint
-- ('new', 'learning', 'review', 'relearning'); no separate validation here.
CREATE OR REPLACE FUNCTION set_card_state(
  p_id    UUID,
  p_state TEXT
) RETURNS VOID AS $$
  UPDATE cards SET state = p_state WHERE id = p_id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION delete_card(p_id UUID)
RETURNS VOID AS $$
  DELETE FROM cards WHERE id = p_id;
$$ LANGUAGE SQL;

-- reads
-- Card snapshot row: same columns and types as the get_card query.
-- Returns zero rows when the card does not exist (callers' query_one/
-- query_opt semantics are unchanged).
CREATE OR REPLACE FUNCTION get_card(p_id UUID)
RETURNS TABLE (
  id               UUID,
  deck_id          UUID,
  state            TEXT,
  interval_days    DOUBLE PRECISION,
  reps             INTEGER,
  lapses           INTEGER,
  last_reviewed_at TIMESTAMPTZ,
  stability        DOUBLE PRECISION,
  difficulty       DOUBLE PRECISION
) AS $$
  SELECT c.id, c.deck_id, c.state, c.interval_days, c.reps, c.lapses,
         c.last_reviewed_at, c.stability, c.difficulty
    FROM cards c
   WHERE c.id = p_id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION count_reviews_for_card(p_card_id UUID)
RETURNS BIGINT AS $$
  SELECT count(*) FROM reviews WHERE card_id = p_card_id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION count_cards_in_deck(p_deck_id UUID)
RETURNS BIGINT AS $$
  SELECT count(*) FROM cards WHERE deck_id = p_deck_id;
$$ LANGUAGE SQL;

-- The card in one deck with the oldest due_at that is due now.
-- Returns zero rows when no card in the deck is due.
-- Study-filter membership for one card: OR within a tag group, AND
-- across groups (jsonb object key -> value-name array); an empty deck
-- list means all decks and an empty jsonb means no tag restriction.
-- plpgsql (not sql) deliberately: this file applies before V6 adds
-- tags.key_name, and sql bodies are validated at creation while
-- plpgsql references resolve at runtime.
CREATE OR REPLACE FUNCTION card_in_study_filter(
  p_card_id    UUID,
  p_deck_ids   UUID[],
  p_tag_filter JSONB
) RETURNS BOOLEAN AS $$
BEGIN
  RETURN (
    SELECT
      (
        p_deck_ids IS NULL
        OR cardinality(p_deck_ids) = 0
        OR EXISTS (
          SELECT 1 FROM cards AS c0
          WHERE c0.id = p_card_id AND c0.deck_id = ANY (p_deck_ids)
        )
      )
      AND NOT EXISTS (
        SELECT 1
        FROM jsonb_each(COALESCE(p_tag_filter, '{}'::jsonb)) AS grp(tag_key, tag_values)
        WHERE NOT EXISTS (
          SELECT 1
          FROM card_tags AS ct
          JOIN tags AS t ON t.id = ct.tag_id
          WHERE ct.card_id = p_card_id
            AND t.key_name = grp.tag_key
            AND t.name IN (SELECT jsonb_array_elements_text(grp.tag_values))
        )
      )
  );
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION next_due_card(p_deck_id UUID)
RETURNS TABLE (
  id            UUID,
  deck_id       UUID,
  front         TEXT,
  back          TEXT,
  due_at        TIMESTAMPTZ,
  state         TEXT,
  interval_days DOUBLE PRECISION,
  ease_factor   DOUBLE PRECISION
) AS $$
  SELECT c.id, c.deck_id, c.front, c.back, c.due_at, c.state,
         c.interval_days, c.ease_factor
    FROM cards c
   WHERE c.deck_id = p_deck_id AND c.due_at <= NOW()
   ORDER BY c.due_at ASC
   LIMIT 1;
$$ LANGUAGE SQL;

-- All decks ordered by name.
CREATE OR REPLACE FUNCTION list_decks()
RETURNS TABLE (
  id          UUID,
  name        TEXT,
  description TEXT
) AS $$
  SELECT d.id, d.name, d.description
    FROM decks d
   ORDER BY d.name;
$$ LANGUAGE SQL;

-- All cards in one deck ordered by front (session-context snapshot).
CREATE OR REPLACE FUNCTION list_cards_in_deck(p_deck_id UUID)
RETURNS TABLE (
  id    UUID,
  front TEXT,
  back  TEXT
) AS $$
  SELECT c.id, c.front, c.back
    FROM cards c
   WHERE c.deck_id = p_deck_id
   ORDER BY c.front;
$$ LANGUAGE SQL;

-- Due/total card counts plus the next future due time for one deck.
-- Aggregates without GROUP BY always return exactly one row, even for an
-- empty deck (0, 0, NULL), matching query_one semantics.
CREATE OR REPLACE FUNCTION deck_progress(p_deck_id UUID)
RETURNS TABLE (
  due_count   BIGINT,
  total_count BIGINT,
  next_due_at TIMESTAMPTZ
) AS $$
  SELECT COUNT(*) FILTER (WHERE due_at <= NOW()),
         COUNT(*),
         MIN(due_at) FILTER (WHERE due_at > NOW())
    FROM cards
   WHERE deck_id = p_deck_id;
$$ LANGUAGE SQL;
