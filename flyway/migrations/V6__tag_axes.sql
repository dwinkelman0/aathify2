-- Flyway V6 — dynamic tag axes: keyed, multi-value tags per card.
--
-- Tag keys are dynamic rows (user/AI-creatable), tag values are scoped
-- per key, and a card may carry any number of values per key. Existing
-- V1 tags are adapted in place from a single global vocabulary to
-- key-scoped values: fresh databases have no tag rows at migration
-- time, so the NOT NULL key column needs no backfill. All database
-- logic lives here per project policy; srs_db methods are thin calls.

CREATE TABLE IF NOT EXISTS tag_keys (
  name        TEXT PRIMARY KEY,
  description TEXT NOT NULL DEFAULT ''
);

INSERT INTO tag_keys (name, description) VALUES
  ('part_of_speech', 'Grammatical category'),
  ('usage', 'Register: formal / informal / slang / neutral')
ON CONFLICT (name) DO NOTHING;

-- Key-scope the V1 tags table: replace the global UNIQUE(name)
-- (constraint tags_name_key) with UNIQUE(key_name, name).
ALTER TABLE tags
  ADD COLUMN IF NOT EXISTS key_name TEXT NOT NULL REFERENCES tag_keys (name);

ALTER TABLE tags DROP CONSTRAINT IF EXISTS tags_name_key;

ALTER TABLE tags
  ADD CONSTRAINT tags_key_name_name_key UNIQUE (key_name, name);

-- Seed reference values per key (tag rows are created as needed by the
-- write functions below; these are the curated starting vocabularies).
INSERT INTO tags (key_name, name) VALUES
  ('part_of_speech', 'noun'),
  ('part_of_speech', 'verb'),
  ('part_of_speech', 'adjective'),
  ('part_of_speech', 'adverb'),
  ('part_of_speech', 'phrase'),
  ('usage', 'formal'),
  ('usage', 'informal'),
  ('usage', 'slang'),
  ('usage', 'neutral')
ON CONFLICT (key_name, name) DO NOTHING;

-- tag keys: write + read
CREATE OR REPLACE FUNCTION create_tag_key(
  p_name        TEXT,
  p_description TEXT
) RETURNS TEXT AS $$
  INSERT INTO tag_keys (name, description)
  VALUES (p_name, COALESCE(p_description, ''))
  ON CONFLICT (name) DO UPDATE SET description = EXCLUDED.description
  RETURNING name;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION list_tag_keys()
RETURNS TABLE (
  name        TEXT,
  description TEXT
) AS $$
  SELECT tk.name, tk.description
  FROM tag_keys AS tk
  ORDER BY tk.name;
$$ LANGUAGE SQL;

-- tags: write (create-as-needed, idempotent per (key, name)) + read
CREATE OR REPLACE FUNCTION create_tag(
  p_key_name TEXT,
  p_name     TEXT
) RETURNS UUID AS $$
  INSERT INTO tags (key_name, name)
  VALUES (p_key_name, p_name)
  ON CONFLICT (key_name, name) DO UPDATE SET name = EXCLUDED.name
  RETURNING id;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION list_tags()
RETURNS TABLE (
  id       UUID,
  key_name TEXT,
  name     TEXT
) AS $$
  SELECT t.id, t.key_name, t.name
  FROM tags AS t
  ORDER BY t.key_name, t.name;
$$ LANGUAGE SQL;

-- card tags: replace one key's values, add/remove single values, list
CREATE OR REPLACE FUNCTION set_card_tags(
  p_card_id   UUID,
  p_key_name  TEXT,
  p_tag_names TEXT[]
) RETURNS VOID AS $$
DECLARE
  v_tag_name TEXT;
  v_tag_id   UUID;
BEGIN
  DELETE FROM card_tags AS ct
  USING tags AS t
  WHERE ct.tag_id = t.id
    AND ct.card_id = p_card_id
    AND t.key_name = p_key_name;
  IF p_tag_names IS NOT NULL THEN
    FOREACH v_tag_name IN ARRAY p_tag_names LOOP
      -- FK on tags.key_name rejects a key that does not exist; the
      -- tag row itself is created on first use under a real key.
      INSERT INTO tags (key_name, name)
      VALUES (p_key_name, v_tag_name)
      ON CONFLICT (key_name, name) DO UPDATE SET name = EXCLUDED.name
      RETURNING id INTO v_tag_id;
      INSERT INTO card_tags (card_id, tag_id)
      VALUES (p_card_id, v_tag_id)
      ON CONFLICT DO NOTHING;
    END LOOP;
  END IF;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE FUNCTION add_card_tag(
  p_card_id   UUID,
  p_key_name  TEXT,
  p_tag_name  TEXT
) RETURNS VOID AS $$
  WITH t AS (
    INSERT INTO tags (key_name, name)
    VALUES (p_key_name, p_tag_name)
    ON CONFLICT (key_name, name) DO UPDATE SET name = EXCLUDED.name
    RETURNING id
  )
  INSERT INTO card_tags (card_id, tag_id)
  SELECT p_card_id, id FROM t
  ON CONFLICT DO NOTHING;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION remove_card_tag(
  p_card_id   UUID,
  p_key_name  TEXT,
  p_tag_name  TEXT
) RETURNS VOID AS $$
  DELETE FROM card_tags AS ct
  USING tags AS t
  WHERE ct.tag_id = t.id
    AND ct.card_id = p_card_id
    AND t.key_name = p_key_name
    AND t.name = p_tag_name;
$$ LANGUAGE SQL;

CREATE OR REPLACE FUNCTION list_card_tags(p_card_id UUID)
RETURNS TABLE (
  key_name TEXT,
  tag_name TEXT
) AS $$
  SELECT t.key_name, t.name
  FROM card_tags AS ct
  JOIN tags AS t ON t.id = ct.tag_id
  WHERE ct.card_id = p_card_id
  ORDER BY t.key_name, t.name;
$$ LANGUAGE SQL;
