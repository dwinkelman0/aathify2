-- Flyway V4 — review planning: the interval/ease step for a grade.
--
-- Why: slice 2c. The card_review example previously graded with fixed
-- Rust-side intervals (Again 0.01 / Hard 1 / Good 3 / Easy 7 days, ease
-- untouched), so the review row never reflected the card's actual state
-- and all scheduling arithmetic lived in Rust, against project policy
-- (AGENTS.md: ALL database logic, scheduling included, lives in SQL;
-- Rust clients only call functions and map rows).
--
-- What: plan_review(p_card_id, p_rating) reads the card's current
-- interval_days/ease_factor and returns the next interval/ease:
--   rating 1 (Again): interval 0.01 (re-due almost immediately),
--                     ease GREATEST(ease - 0.2, 1.3)
--   rating 2 (Hard):  interval GREATEST(interval * 1.2, 1.0), ease unchanged
--   rating 3 (Good):  first review (interval <= 0) -> 3.0,
--                     else interval * ease, ease unchanged
--   rating 4 (Easy):  first review (interval <= 0) -> 7.0,
--                     else interval * ease * 1.3, ease + 0.15
-- Prototype SM-2-flavored intervals; FSRS stability/difficulty stay
-- deferred (this function never touches cards.stability/difficulty and
-- the review write still receives NULLs for them).
--
-- cards.ease_factor is NOT NULL DEFAULT 2.5 and interval_days NOT NULL
-- DEFAULT 0 (V1), so the card row needs no COALESCE. A missing card id
-- returns zero rows (the Rust query_one surfaces an error); a rating
-- outside 1..=4 fails fast here, mirroring the reviews.rating CHECK.

CREATE OR REPLACE FUNCTION plan_review(
  p_card_id UUID,
  p_rating  SMALLINT
) RETURNS TABLE (
  interval_after DOUBLE PRECISION,
  ease_after     DOUBLE PRECISION
) AS $$
BEGIN
  -- Mirror the reviews.rating CHECK (BETWEEN 1 AND 4): fail fast rather
  -- than plan NULL columns the write would reject anyway.
  IF p_rating NOT BETWEEN 1 AND 4 THEN
    RAISE EXCEPTION 'plan_review: rating % out of range 1..=4', p_rating;
  END IF;

  RETURN QUERY
    SELECT
      CASE
        WHEN p_rating = 1 THEN 0.01
        WHEN p_rating = 2 THEN GREATEST(c.interval_days * 1.2, 1.0)
        WHEN p_rating = 3 THEN CASE
                                 WHEN c.interval_days <= 0 THEN 3.0
                                 ELSE c.interval_days * c.ease_factor
                               END
        WHEN p_rating = 4 THEN CASE
                                 WHEN c.interval_days <= 0 THEN 7.0
                                 ELSE c.interval_days * c.ease_factor * 1.3
                               END
      END,
      CASE
        WHEN p_rating = 1 THEN GREATEST(c.ease_factor - 0.2, 1.3)
        WHEN p_rating = 4 THEN c.ease_factor + 0.15
        ELSE c.ease_factor
      END
    FROM cards c
    WHERE c.id = p_card_id;
END;
$$ LANGUAGE plpgsql;
