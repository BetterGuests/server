-- +goose Up
-- Selfie comparison compliance (docs/identity/FACE_MATCH_REGIONS.md).
--
-- 1. A new face_status, not_offered_region: the person opted in, but the
--    ID's issuing state is excluded (CO, IL, MD, TX, WA) or couldn't be
--    read, so no face was measured and the selfie was deleted at once.
-- 2. Face results are erased as soon as the check is decided, instead of
--    after 3 years. The score's only purpose is the reviewer's decision;
--    BIPA (740 ILCS 14/15(a)) requires destruction once the purpose is
--    satisfied, and keeping less is safer in every state. A legal hold
--    still keeps them.
--
-- Must run after 00096 (progressive verification, server #33).

ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_face_status_check,
    ADD CONSTRAINT identity_sessions_face_status_check CHECK (face_status IN (
        'compared', 'no_face_on_document', 'no_face_in_selfie', 'unavailable', 'not_offered_region'));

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

UPDATE app.identity_sessions SET face_status = 'unavailable' WHERE face_status = 'not_offered_region';
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_face_status_check,
    ADD CONSTRAINT identity_sessions_face_status_check CHECK (face_status IN (
        'compared', 'no_face_on_document', 'no_face_in_selfie', 'unavailable'));
