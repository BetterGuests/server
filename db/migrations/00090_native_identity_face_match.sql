-- +goose Up
ALTER TABLE app.identity_sessions
    ADD COLUMN face_status text CHECK (face_status IN (
        'compared', 'no_face_on_document', 'no_face_in_selfie', 'unavailable')),
    ADD COLUMN face_score numeric(4,3) CHECK (face_score BETWEEN -1 AND 1),
    ADD COLUMN face_several_in_selfie boolean,
    ADD CONSTRAINT identity_sessions_face_needs_consent CHECK (
        face_status IS NULL OR policy_version LIKE 'native-id-face-%'),
    ADD CONSTRAINT identity_sessions_face_score_shape CHECK (
        (face_score IS NOT NULL) = (face_status IS NOT DISTINCT FROM 'compared')),
    DROP CONSTRAINT identity_sessions_assurance_check,
    ADD CONSTRAINT identity_sessions_assurance_check CHECK (assurance IN (
        'none', 'document_received', 'document_readable', 'format_validated', 'selfie_compared'));

ALTER TABLE app.identity_documents
    DROP CONSTRAINT identity_documents_side_check,
    ADD CONSTRAINT identity_documents_side_check CHECK (side IN ('front', 'back', 'passport', 'selfie'));

DROP POLICY identity_documents_insert ON app.identity_documents;
CREATE POLICY identity_documents_insert ON app.identity_documents
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND deleted_at IS NULL AND EXISTS (
        SELECT 1 FROM app.identity_sessions s
        WHERE s.id = identity_documents.session_id AND s.account_id = app.current_user_id()
          AND s.state IN ('awaiting_document', 'document_received')
          AND (identity_documents.side <> 'selfie' OR s.policy_version LIKE 'native-id-face-%')));

GRANT UPDATE (face_status, face_score, face_several_in_selfie) ON app.identity_sessions TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.identity_erase_face_scores()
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

REVOKE ALL ON FUNCTION app.identity_erase_face_scores() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identity_erase_face_scores() TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.identity_erase_face_scores();

DROP POLICY identity_documents_insert ON app.identity_documents;
CREATE POLICY identity_documents_insert ON app.identity_documents
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND deleted_at IS NULL AND EXISTS (
        SELECT 1 FROM app.identity_sessions s
        WHERE s.id = identity_documents.session_id AND s.account_id = app.current_user_id()
          AND s.state IN ('awaiting_document', 'document_received')));

ALTER TABLE app.identity_documents
    DROP CONSTRAINT identity_documents_side_check,
    ADD CONSTRAINT identity_documents_side_check CHECK (side IN ('front', 'back', 'passport')) NOT VALID;

ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_assurance_check,
    DROP CONSTRAINT identity_sessions_face_score_shape,
    DROP CONSTRAINT identity_sessions_face_needs_consent,
    DROP COLUMN face_several_in_selfie,
    DROP COLUMN face_score,
    DROP COLUMN face_status;

UPDATE app.identity_sessions SET assurance = 'format_validated' WHERE assurance = 'selfie_compared';

ALTER TABLE app.identity_sessions
    ADD CONSTRAINT identity_sessions_assurance_check CHECK (assurance IN (
        'none', 'document_received', 'document_readable', 'format_validated'));
