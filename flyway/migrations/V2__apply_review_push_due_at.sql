-- Flyway V2 — advance due_at/state in apply_review_push.
--
-- Why: the V1 function (V1__initial.sql) updated interval_days/ease/stability/
-- difficulty/reps/lapses/last_reviewed_at/updated_at but never touched
-- due_at or state, so a graded card kept its insert-time due_at (NOW()) and
-- stayed in state 'new' forever — every next-due-card query kept returning it
-- and deck progress counts never moved after a review.
--
-- What changed: only the causal-update branch (p_reviewed_at newer than
-- card.updated_at) additionally sets:
--   due_at = p_reviewed_at + p_interval_after days.
--     p_interval_after is DOUBLE PRECISION (fractional learning steps);
--     make_interval's `days` argument is INTEGER and float8 has no implicit
--     cast to int4 in function calls (a `days =>` call would error, and an
--     explicit cast would truncate e.g. 0.5-day steps to 0), so the interval
--     is built as `p_interval_after * interval '1 day'`, exact for doubles.
--   state = CASE
--     p_rating = 1                -> 'relearning' when the OLD state was
--                                    'review' (a lapse), else 'learning'
--     p_interval_after <= 0       -> 'learning' (rating > 1: short step,
--                                    re-due at the review time)
--     otherwise                   -> 'review'
--
-- Everything else is copied verbatim from V1: the exact signature (16
-- parameters, same names/types/order), the FOR UPDATE card lock, the
-- idempotent review insert (ON CONFLICT DO NOTHING; a duplicate push
-- returns FALSE without touching the card), the stale-replay guard (a push
-- older than card.updated_at inserts the review row but leaves the card
-- untouched), and the reps (rating > 1) / lapses (rating = 1) increments.
-- Timestamps stay causal: due_at is derived from p_reviewed_at, never NOW().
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
      due_at           = p_reviewed_at + p_interval_after * interval '1 day',
      state            = CASE
                           WHEN p_rating = 1 THEN
                             CASE WHEN cards.state = 'review' THEN 'relearning'
                                  ELSE 'learning' END
                           WHEN p_interval_after <= 0 THEN 'learning'
                           ELSE 'review'
                         END,
      reps             = reps + CASE WHEN p_rating > 1 THEN 1 ELSE 0 END,
      lapses           = lapses + CASE WHEN p_rating = 1 THEN 1 ELSE 0 END,
      last_reviewed_at = p_reviewed_at,
      updated_at       = p_reviewed_at
    WHERE id = p_card_id;
  END IF;

  RETURN TRUE;
END;
$$ LANGUAGE plpgsql;
