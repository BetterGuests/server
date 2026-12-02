-- +goose Up
-- Selfie comparison: erase face results as soon as the check is decided,
-- instead of after 3 years (00090). The score's only purpose is the
-- reviewer's decision; BIPA (740 ILCS 14/15(a)) requires destroying
-- biometric data once the purpose of collecting it is satisfied. A legal
-- hold still keeps them. Not reviewed by a lawyer.
--
-- Numbered after 00097 (progressive verification, server #33): merge #33
-- first.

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
