-- +goose Up
-- Replay protection for signed calls to the identity-verification service
-- that holds across replicas: each request nonce is recorded once here.
-- The service reaches the table only through the two functions below.

CREATE TABLE app.identity_request_nonces (
    nonce    text PRIMARY KEY CHECK (length(nonce) BETWEEN 1 AND 64),
    seen_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX identity_request_nonces_seen_at_idx ON app.identity_request_nonces (seen_at);

ALTER TABLE app.identity_request_nonces ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.identity_request_nonces FORCE ROW LEVEL SECURITY;

-- The API role gets no direct access (every table needs an app policy, so
-- this one is an explicit deny).
CREATE POLICY identity_request_nonces_none ON app.identity_request_nonces
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY identity_request_nonces_migrator ON app.identity_request_nonces
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

-- +goose StatementBegin
CREATE FUNCTION app.identity_remember_nonce(presented text)
RETURNS boolean
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH inserted AS (
        INSERT INTO app.identity_request_nonces (nonce) VALUES (presented)
        ON CONFLICT (nonce) DO NOTHING
        RETURNING 1
    )
    SELECT EXISTS (SELECT 1 FROM inserted)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.identity_forget_old_nonces()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    removed integer;
BEGIN
    DELETE FROM app.identity_request_nonces WHERE seen_at < now() - interval '10 minutes';
    GET DIAGNOSTICS removed = ROW_COUNT;
    RETURN removed;
END;
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.identity_remember_nonce(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.identity_forget_old_nonces() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identity_remember_nonce(text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.identity_forget_old_nonces() TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.identity_forget_old_nonces();
DROP FUNCTION app.identity_remember_nonce(text);
DROP TABLE app.identity_request_nonces;
