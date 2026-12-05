-- +goose Up

-- OAuth for AI agents (ChatGPT, Claude). Secrets are stored only as SHA-256 hashes.
-- These tables are read before anyone is signed in (the token endpoint), so the app
-- role gets plain access; nothing here is exposed by any user-facing query.

CREATE TABLE app.oauth_clients (
    id            text PRIMARY KEY,
    name          text        NOT NULL CHECK (length(name) BETWEEN 1 AND 100),
    redirect_uris text[]      NOT NULL CHECK (cardinality(redirect_uris) BETWEEN 1 AND 5),
    created_at    timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE app.oauth_codes (
    code_hash      text PRIMARY KEY,
    client_id      text        NOT NULL REFERENCES app.oauth_clients (id) ON DELETE CASCADE,
    account_id     uuid        NOT NULL REFERENCES app.accounts (id),
    redirect_uri   text        NOT NULL,
    code_challenge text        NOT NULL,
    expires_at     timestamptz NOT NULL,
    used_at        timestamptz,
    created_at     timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX oauth_codes_client_idx ON app.oauth_codes (client_id);
CREATE INDEX oauth_codes_account_idx ON app.oauth_codes (account_id);
CREATE INDEX oauth_codes_expiry_idx ON app.oauth_codes (expires_at);

CREATE TABLE app.oauth_tokens (
    token_hash text PRIMARY KEY,
    kind       text        NOT NULL CHECK (kind IN ('access', 'refresh')),
    client_id  text        NOT NULL REFERENCES app.oauth_clients (id) ON DELETE CASCADE,
    account_id uuid        NOT NULL REFERENCES app.accounts (id),
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX oauth_tokens_client_idx ON app.oauth_tokens (client_id);
CREATE INDEX oauth_tokens_account_idx ON app.oauth_tokens (account_id);
CREATE INDEX oauth_tokens_expiry_idx ON app.oauth_tokens (expires_at);

ALTER TABLE app.oauth_clients ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.oauth_clients FORCE ROW LEVEL SECURITY;
ALTER TABLE app.oauth_codes ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.oauth_codes FORCE ROW LEVEL SECURITY;
ALTER TABLE app.oauth_tokens ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.oauth_tokens FORCE ROW LEVEL SECURITY;

CREATE POLICY oauth_clients_all ON app.oauth_clients FOR ALL TO __APP_ROLE__ USING (true) WITH CHECK (true);
CREATE POLICY oauth_codes_all ON app.oauth_codes FOR ALL TO __APP_ROLE__ USING (true) WITH CHECK (true);
CREATE POLICY oauth_tokens_all ON app.oauth_tokens FOR ALL TO __APP_ROLE__ USING (true) WITH CHECK (true);

GRANT SELECT, INSERT ON app.oauth_clients TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE, DELETE ON app.oauth_codes TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE, DELETE ON app.oauth_tokens TO __APP_ROLE__;

-- +goose Down

DROP TABLE app.oauth_tokens;
DROP TABLE app.oauth_codes;
DROP TABLE app.oauth_clients;
