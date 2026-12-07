-- +goose Up

-- family_id ties every token from one sign-in together, so a replayed refresh
-- token can end the whole connection. last_used_at feeds the "Connected apps" list.
ALTER TABLE app.oauth_tokens ADD COLUMN family_id uuid;
UPDATE app.oauth_tokens SET family_id = gen_random_uuid() WHERE family_id IS NULL;
ALTER TABLE app.oauth_tokens ALTER COLUMN family_id SET NOT NULL;
ALTER TABLE app.oauth_tokens ADD COLUMN last_used_at timestamptz;
CREATE INDEX oauth_tokens_family_idx ON app.oauth_tokens (family_id);

ALTER TABLE app.oauth_codes ADD COLUMN family_id uuid;
UPDATE app.oauth_codes SET family_id = gen_random_uuid() WHERE family_id IS NULL;
ALTER TABLE app.oauth_codes ALTER COLUMN family_id SET NOT NULL;

-- +goose Down

ALTER TABLE app.oauth_codes DROP COLUMN family_id;
DROP INDEX app.oauth_tokens_family_idx;
ALTER TABLE app.oauth_tokens DROP COLUMN last_used_at;
ALTER TABLE app.oauth_tokens DROP COLUMN family_id;
