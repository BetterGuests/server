-- +goose Up
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.revoke_native_verification(target_session uuid)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    revoked app.identity_sessions%ROWTYPE;
BEGIN
    IF NOT app.is_admin() THEN
        RAISE EXCEPTION 'only the team can revoke a verification' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO revoked FROM app.identity_sessions s WHERE s.id = target_session FOR UPDATE;
    IF NOT FOUND OR revoked.state <> 'revoked' OR revoked.verification_id IS NULL THEN
        RETURN false;
    END IF;
    UPDATE app.identity_verifications SET revoked_at = now(), updated_at = now()
    WHERE account_id = revoked.account_id AND status = 'completed' AND revoked_at IS NULL;
    RETURN true;
END;
$$;
-- +goose StatementEnd

-- +goose Down
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.revoke_native_verification(target_session uuid)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    revoked app.identity_sessions%ROWTYPE;
BEGIN
    IF NOT app.is_admin() THEN
        RAISE EXCEPTION 'only the team can revoke a verification' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO revoked FROM app.identity_sessions s WHERE s.id = target_session FOR UPDATE;
    IF NOT FOUND OR revoked.state <> 'revoked' OR revoked.verification_id IS NULL THEN
        RETURN false;
    END IF;
    UPDATE app.identity_verifications SET revoked_at = now(), updated_at = now()
    WHERE id = revoked.verification_id AND revoked_at IS NULL;
    RETURN true;
END;
$$;
-- +goose StatementEnd
