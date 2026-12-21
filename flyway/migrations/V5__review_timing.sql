-- Flyway V5 — review profiles: all scheduling parameters in one table.
--
-- Why: every number that shapes a review schedule — the status window,
-- fresh/lapse Again steps, Hard minimum, Good/Easy first-review steps,
-- and the algorithm constants (Hard/Easy interval multipliers, ease
-- deltas and floor). They belong together as a named review profile: the profile
-- table below is the single source of truth for ALL scheduling
-- parameters (timing + multipliers/ease), the frontend passes only a
-- profile name, and the scheduling structure — which branch applies,
-- rating validation — stays in SQL per project policy (AGENTS.md).
--
-- The seeded 'default' profile carries these values:
--   hard_multiplier 1.2, easy_multiplier 1.3, again_ease_delta 0.2,
--   hard_ease_delta 0.0, ease_floor 1.3, easy_ease_delta 0.15,
--   fresh_again_days 1.0/1440.0 (~1 minute), lapse_again_days 0.01,
--   hard_min_days 1.0, hard_first_days 1.0, good_first_days 3.0,
--   easy_first_days 7.0,
--   growth_floor_days 0.0, status_window_hours 6.0.
--
-- The seeded 'anki' profile is calibrated to Anki's deck-options
-- defaults (https://docs.ankiweb.net/deck-options): starting ease 2.5
-- (the schema default on cards), ease floor 1.3, ease deltas Again
-- -0.20 / Hard -0.15 / Good 0 / Easy +0.15, Hard interval x1.2, Easy
-- interval x1.3 over the Good interval, graduating Good 1 day and
-- Easy 4 days, learning steps 1m/10m (first Again step 1m, first Hard
-- step ~6m — the average of the learning steps, as in Anki) and
-- relearning (lapse) step 10m, and a growth floor: a new interval is
-- at least the previous interval + 1 day (review cards). The
-- learning-step sequence is not modeled beyond these first-step
-- intervals, and fuzz is deferred (explicitly not modeled).
--
-- deck_review_status(p_deck_id, p_profile_name): per-deck bucket counts
-- for the status bar — due now, due within the profile's status window,
-- reviewed within the window without being due again within it — plus
-- next_due_at, MIN(due_at) over future dues (NULL when nothing is
-- scheduled ahead). All column references are alias-qualified so
-- RETURNS TABLE output names can never shadow real table columns, and
-- the window is `pr.status_window_hours * interval '1 hour'` in every
-- FILTER. `review_profiles LEFT JOIN cards ... GROUP BY pr.name`
-- (not a plain JOIN + aggregate, which would return one zero row
-- either way) means an unknown profile returns zero rows (the Rust
-- query_one errors, fail-fast), while a valid profile over an empty
-- deck still returns the single aggregate row (0, 0, 0, NULL).
--
-- plan_review(p_card_id, p_rating, p_profile_name): the profile row is
-- loaded INTO STRICT (an unknown profile raises), then —
--   rating 1 (Again): fresh card (state='new' AND reps=0) ->
--                       pr.fresh_again_days, otherwise (lapse) ->
--                       pr.lapse_again_days;
--                     ease GREATEST(ease - pr.again_ease_delta,
--                                   pr.ease_floor) in both cases
--   rating 2 (Hard):  first review (interval <= 0) ->
--                       pr.hard_first_days, else
--                       GREATEST(interval * pr.hard_multiplier,
--                                pr.hard_min_days), ease
--                     GREATEST(ease - pr.hard_ease_delta, pr.ease_floor)
--   rating 3 (Good):  first review (interval <= 0) -> pr.good_first_days,
--                     else interval * ease, ease unchanged
--   rating 4 (Easy):  first review (interval <= 0) -> pr.easy_first_days,
--                     else interval * ease * pr.easy_multiplier,
--                     ease + pr.easy_ease_delta
--   Ratings 2/3/4 wrap the computed interval in GREATEST(computed,
--   interval + pr.growth_floor_days) — but only when interval > 0: the
--   growth floor is a review-card rule and must not override a fresh
--   card's first step (e.g. Anki's ~6m fresh Hard would otherwise be
--   floored to 1 day). Rating 1 is not wrapped at all. All computed
--   values are >= 0 (column CHECKs), so the fresh floor term is 0.
--
-- Postgres treats a changed argument list as a new function (and a
-- changed RETURNS TABLE column name cannot be replaced in place), so
-- every superseded signature is dropped first; re-applying this file
-- on any evolved scratch database works.

DROP FUNCTION IF EXISTS plan_review(UUID, SMALLINT);
DROP FUNCTION IF EXISTS plan_review(UUID, SMALLINT, DOUBLE PRECISION, DOUBLE PRECISION, DOUBLE PRECISION, DOUBLE PRECISION, DOUBLE PRECISION);
DROP FUNCTION IF EXISTS plan_review(UUID, SMALLINT, TEXT);
DROP FUNCTION IF EXISTS deck_review_status(UUID);
DROP FUNCTION IF EXISTS deck_review_status(UUID, DOUBLE PRECISION);
DROP FUNCTION IF EXISTS deck_review_status(UUID, TEXT);

CREATE TABLE IF NOT EXISTS review_profiles (
  name                TEXT PRIMARY KEY,
  hard_multiplier     DOUBLE PRECISION NOT NULL CHECK (hard_multiplier > 0),
  easy_multiplier     DOUBLE PRECISION NOT NULL CHECK (easy_multiplier > 0),
  again_ease_delta    DOUBLE PRECISION NOT NULL,
  hard_ease_delta     DOUBLE PRECISION NOT NULL CHECK (hard_ease_delta >= 0),
  ease_floor          DOUBLE PRECISION NOT NULL CHECK (ease_floor > 0),
  easy_ease_delta     DOUBLE PRECISION NOT NULL,
  fresh_again_days    DOUBLE PRECISION NOT NULL CHECK (fresh_again_days >= 0),
  lapse_again_days    DOUBLE PRECISION NOT NULL CHECK (lapse_again_days >= 0),
  hard_min_days       DOUBLE PRECISION NOT NULL CHECK (hard_min_days >= 0),
  hard_first_days     DOUBLE PRECISION NOT NULL CHECK (hard_first_days >= 0),
  good_first_days     DOUBLE PRECISION NOT NULL CHECK (good_first_days >= 0),
  easy_first_days     DOUBLE PRECISION NOT NULL CHECK (easy_first_days >= 0),
  growth_floor_days   DOUBLE PRECISION NOT NULL CHECK (growth_floor_days >= 0),
  status_window_hours DOUBLE PRECISION NOT NULL CHECK (status_window_hours > 0)
);

INSERT INTO review_profiles (
  name, hard_multiplier, easy_multiplier, again_ease_delta,
  hard_ease_delta, ease_floor, easy_ease_delta, fresh_again_days,
  lapse_again_days, hard_min_days, hard_first_days, good_first_days,
  easy_first_days, growth_floor_days, status_window_hours
) VALUES (
  'default', 1.2, 1.3, 0.2, 0.0, 1.3, 0.15,
  1.0 / 1440.0, 0.01, 1.0, 1.0, 3.0, 7.0, 0.0, 6.0
) ON CONFLICT (name) DO NOTHING;

INSERT INTO review_profiles (
  name, hard_multiplier, easy_multiplier, again_ease_delta,
  hard_ease_delta, ease_floor, easy_ease_delta, fresh_again_days,
  lapse_again_days, hard_min_days, hard_first_days, good_first_days,
  easy_first_days, growth_floor_days, status_window_hours
) VALUES (
  'anki', 1.2, 1.3, 0.2, 0.15, 1.3, 0.15,
  1.0 / 1440.0, 10.0 / 1440.0, 1.0, 6.0 / 1440.0, 1.0, 4.0, 1.0, 6.0
) ON CONFLICT (name) DO NOTHING;

CREATE FUNCTION deck_review_status(
  p_deck_id      UUID,
  p_profile_name TEXT
) RETURNS TABLE (
  immediate_count         BIGINT,
  due_within_window_count BIGINT,
  recently_reviewed_count BIGINT,
  next_due_at             TIMESTAMPTZ
) AS $$
  SELECT COUNT(*) FILTER (WHERE c.due_at <= NOW()),
         COUNT(*) FILTER (
           WHERE c.due_at > NOW()
             AND c.due_at <= NOW() + pr.status_window_hours * interval '1 hour'
         ),
         COUNT(*) FILTER (
           WHERE c.last_reviewed_at > NOW() - pr.status_window_hours * interval '1 hour'
             AND c.due_at > NOW() + pr.status_window_hours * interval '1 hour'
         ),
         MIN(c.due_at) FILTER (WHERE c.due_at > NOW())
    FROM review_profiles pr
    LEFT JOIN cards c ON c.deck_id = p_deck_id
   WHERE pr.name = p_profile_name
   GROUP BY pr.name;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION deck_review_status_filtered(
  p_deck_ids     UUID[],
  p_tag_filter   JSONB,
  p_profile_name TEXT
) RETURNS TABLE (
  immediate_count         BIGINT,
  due_within_window_count BIGINT,
  recently_reviewed_count BIGINT,
  next_due_at             TIMESTAMPTZ
) AS $$
  SELECT COUNT(*) FILTER (WHERE c.due_at <= NOW()),
         COUNT(*) FILTER (
           WHERE c.due_at > NOW()
             AND c.due_at <= NOW() + pr.status_window_hours * interval '1 hour'
         ),
         COUNT(*) FILTER (
           WHERE c.last_reviewed_at > NOW() - pr.status_window_hours * interval '1 hour'
             AND c.due_at > NOW() + pr.status_window_hours * interval '1 hour'
         ),
         MIN(c.due_at) FILTER (WHERE c.due_at > NOW())
    FROM review_profiles pr
    LEFT JOIN cards c
      ON card_in_study_filter(c.id, p_deck_ids, p_tag_filter)
   WHERE pr.name = p_profile_name
   GROUP BY pr.name;
$$ LANGUAGE SQL;

CREATE FUNCTION plan_review(
  p_card_id      UUID,
  p_rating       SMALLINT,
  p_profile_name TEXT
) RETURNS TABLE (
  interval_after DOUBLE PRECISION,
  ease_after     DOUBLE PRECISION
) AS $$
DECLARE
  pr review_profiles%ROWTYPE;
BEGIN
  -- Mirror the reviews.rating CHECK (BETWEEN 1 AND 4): fail fast rather
  -- than plan NULL columns the write would reject anyway.
  IF p_rating NOT BETWEEN 1 AND 4 THEN
    RAISE EXCEPTION 'plan_review: rating % out of range 1..=4', p_rating;
  END IF;

  -- Fail fast on an unknown profile: STRICT raises when no row matches.
  SELECT * INTO STRICT pr
    FROM review_profiles
   WHERE name = p_profile_name;

  RETURN QUERY
    SELECT
      CASE
        WHEN p_rating = 1 THEN CASE
                                 WHEN c.state = 'new' AND c.reps = 0 THEN pr.fresh_again_days
                                 ELSE pr.lapse_again_days
                               END
        WHEN p_rating = 2 THEN GREATEST(
                                 CASE
                                   WHEN c.interval_days <= 0 THEN pr.hard_first_days
                                   ELSE GREATEST(c.interval_days * pr.hard_multiplier, pr.hard_min_days)
                                 END,
                                 CASE
                                   WHEN c.interval_days > 0 THEN c.interval_days + pr.growth_floor_days
                                   ELSE 0.0
                                 END
                               )
        WHEN p_rating = 3 THEN GREATEST(
                                 CASE
                                   WHEN c.interval_days <= 0 THEN pr.good_first_days
                                   ELSE c.interval_days * c.ease_factor
                                 END,
                                 CASE
                                   WHEN c.interval_days > 0 THEN c.interval_days + pr.growth_floor_days
                                   ELSE 0.0
                                 END
                               )
        WHEN p_rating = 4 THEN GREATEST(
                                 CASE
                                   WHEN c.interval_days <= 0 THEN pr.easy_first_days
                                   ELSE c.interval_days * c.ease_factor * pr.easy_multiplier
                                 END,
                                 CASE
                                   WHEN c.interval_days > 0 THEN c.interval_days + pr.growth_floor_days
                                   ELSE 0.0
                                 END
                               )
      END,
      CASE
        WHEN p_rating = 1 THEN GREATEST(c.ease_factor - pr.again_ease_delta, pr.ease_floor)
        WHEN p_rating = 2 THEN GREATEST(c.ease_factor - pr.hard_ease_delta, pr.ease_floor)
        WHEN p_rating = 4 THEN c.ease_factor + pr.easy_ease_delta
        ELSE c.ease_factor
      END
    FROM cards c
    WHERE c.id = p_card_id;
END;
$$ LANGUAGE plpgsql;

-- deck_workload_forecast(p_deck_ids, p_tag_filter, p_profile_name, p_days):
-- expected reviews per day over the next p_days days for cards matching
-- the study filter. Prototype model, not FSRS-accurate: each card is
-- simulated along the Good path (rating 3, incl. the growth-floor wrap)
-- from its current due_at/interval/ease, counting 1/(1-0.15) expected
-- reviews per scheduled event — a geometric lapse-repeat expectation at
-- a 15% lapse rate (fresh/lapse Again repeats land same-day because
-- profile Again intervals are << 1 day, so the factor is applied per
-- scheduled event as the approximation). Day buckets are whole days
-- from date_trunc('day', NOW()); the simulation stops at the horizon
-- end (or 100 steps per card). Unknown profile raises (STRICT), like
-- plan_review.
CREATE OR REPLACE FUNCTION deck_workload_forecast(
  p_deck_ids     UUID[],
  p_tag_filter   JSONB,
  p_profile_name TEXT,
  p_days         INT
) RETURNS TABLE (
  day_offset     INT,
  expected_cards DOUBLE PRECISION
) AS $$
DECLARE
  pr review_profiles%ROWTYPE;
  v_day0 TIMESTAMPTZ := date_trunc('day', NOW());
  v_horizon TIMESTAMPTZ;
  v_counts DOUBLE PRECISION[];
  v_card RECORD;
  v_due TIMESTAMPTZ;
  v_interval DOUBLE PRECISION;
  v_next DOUBLE PRECISION;
  v_offset INT;
  v_steps INT;
  c_repeat CONSTANT DOUBLE PRECISION := 1.0 / (1.0 - 0.15);
BEGIN
  SELECT * INTO STRICT pr
    FROM review_profiles
   WHERE name = p_profile_name;

  v_horizon := v_day0 + p_days * interval '1 day';
  v_counts := ARRAY_FILL(0.0::DOUBLE PRECISION, ARRAY[GREATEST(p_days, 0)]);

  FOR v_card IN
    SELECT c.due_at, c.interval_days, c.ease_factor
      FROM cards c
     WHERE card_in_study_filter(c.id, p_deck_ids, p_tag_filter)
  LOOP
    v_due := v_card.due_at;
    v_interval := v_card.interval_days;
    v_steps := 0;
    WHILE v_due < v_horizon AND v_steps < 100 LOOP
      v_offset := GREATEST(
        0,
        floor(extract(epoch FROM (v_due - v_day0)) / 86400)::INT
      );
      IF v_offset < p_days THEN
        v_counts[v_offset + 1] := v_counts[v_offset + 1] + c_repeat;
      END IF;
      v_next := GREATEST(
        CASE
          WHEN v_interval <= 0 THEN pr.good_first_days
          ELSE v_interval * v_card.ease_factor
        END,
        CASE
          WHEN v_interval > 0 THEN v_interval + pr.growth_floor_days
          ELSE 0.0
        END
      );
      v_due := v_due + v_next * interval '1 day';
      v_interval := v_next;
      v_steps := v_steps + 1;
    END LOOP;
  END LOOP;

  RETURN QUERY
    SELECT gs, v_counts[gs + 1]
      FROM generate_series(0, GREATEST(p_days, 1) - 1) AS gs;
END;
$$ LANGUAGE plpgsql;
