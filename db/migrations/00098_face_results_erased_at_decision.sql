-- +goose Up

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_erase_face_scores()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    erased integer;
BEGIN
    UPDATE app.identity_sessions
    SET face_status = NULL, face_score = NULL, face_several_in_selfie = NULL, updated_at = now()
    WHERE face_status IS NOT NULL AND legal_hold_at IS NULL
      AND state IN ('verified', 'rejected', 'expired', 'cancelled', 'revoked');
    GET DIAGNOSTICS erased = ROW_COUNT;
    RETURN erased;
END;
$$;
-- +goose StatementEnd

-- +goose Down
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_erase_face_scores()
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    erased integer;
BEGIN
    UPDATE app.identity_sessions
    SET face_status = NULL, face_score = NULL, face_several_in_selfie = NULL, updated_at = now()
    WHERE face_status IS NOT NULL AND legal_hold_at IS NULL
      AND state IN ('verified', 'rejected', 'expired', 'cancelled', 'revoked')
      AND (app.account_is_deleted(account_id) OR created_at <= now() - interval '3 years');
    GET DIAGNOSTICS erased = ROW_COUNT;
    RETURN erased;
END;
$$;
-- +goose StatementEnd
