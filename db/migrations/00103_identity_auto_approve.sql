-- +goose Up
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_review_reasons_check,
    ADD CONSTRAINT identity_sessions_review_reasons_check CHECK (review_reasons <@ ARRAY[
        'barcode_unreadable', 'mrz_unreadable', 'mrz_check_failed', 'document_expired',
        'fields_inconsistent', 'quality_low', 'processing_error', 'unsupported_document',
        'under_age', 'name_mismatch', 'name_missing']::text[]);

ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_decision_reason_check,
    ADD CONSTRAINT identity_sessions_decision_reason_check CHECK (decision_reason IN (
        'document_reviewed', 'unreadable', 'expired', 'mismatch', 'suspected_tampering',
        'unsupported_document', 'review_window_closed', 'revoked_by_team', 'account_deleted',
        'auto_checked'));

ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_decision_shape,
    DROP CONSTRAINT identity_sessions_verified_has_record,
    ADD CONSTRAINT identity_sessions_decision_shape CHECK (decided_by IS NULL OR decided_at IS NOT NULL),
    ADD CONSTRAINT identity_sessions_verified_has_record CHECK (
        state <> 'verified' OR decided_by IS NOT NULL OR decision_reason = 'auto_checked');

DROP POLICY identity_sessions_migrator_update ON app.identity_sessions;
CREATE POLICY identity_sessions_migrator_update ON app.identity_sessions
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true)
    WITH CHECK (state <> 'verified' OR decided_by IS NOT NULL OR decision_reason = 'auto_checked');

-- +goose StatementBegin
CREATE FUNCTION app.identity_auto_approve(target_session uuid)
RETURNS uuid
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    checked app.identity_sessions%ROWTYPE;
    record_id uuid := gen_random_uuid();
BEGIN
    SELECT * INTO checked FROM app.identity_sessions s WHERE s.id = target_session FOR UPDATE;
    IF NOT FOUND OR checked.account_id IS DISTINCT FROM app.current_user_id() THEN
        RAISE EXCEPTION 'not your ID check' USING ERRCODE = '42501';
    END IF;
    IF checked.state <> 'manual_review'
       OR checked.assurance <> 'format_validated'
       OR cardinality(checked.review_reasons) <> 0
       OR checked.signals ->> 'name_matches' IS DISTINCT FROM 'true'
       OR checked.face_status IS NOT NULL
       OR checked.verification_id IS NOT NULL
       OR checked.decided_at IS NOT NULL THEN
        RAISE EXCEPTION 'this ID check needs a person to review it' USING ERRCODE = '42501';
    END IF;
    UPDATE app.identity_sessions
    SET state = 'verified', decided_at = now(), decision_reason = 'auto_checked', updated_at = now()
    WHERE id = checked.id;
    INSERT INTO app.identity_verifications
        (id, account_id, persona_inquiry_id, status, review_state, reviewed_by, reviewed_at, created_at, updated_at)
    VALUES (record_id, checked.account_id, 'native_' || replace(checked.id::text, '-', ''), 'completed',
            'cleared', NULL, now(), now(), now());
    UPDATE app.identity_sessions SET verification_id = record_id WHERE id = checked.id;
    INSERT INTO app.identity_audit_events (id, session_id, account_id, actor_id, event, detail)
    VALUES (gen_random_uuid(), checked.id, checked.account_id, checked.account_id, 'auto_approved', 'name_matched');
    RETURN record_id;
END;
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.identity_auto_approve(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identity_auto_approve(uuid) TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.identity_auto_approve(uuid);
DROP POLICY identity_sessions_migrator_update ON app.identity_sessions;
CREATE POLICY identity_sessions_migrator_update ON app.identity_sessions
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (state <> 'verified' OR decided_by IS NOT NULL);
UPDATE app.identity_sessions SET state = 'revoked', decided_by = (SELECT id FROM app.accounts ORDER BY created_at LIMIT 1)
    WHERE state = 'verified' AND decided_by IS NULL;
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_decision_shape,
    DROP CONSTRAINT identity_sessions_verified_has_record,
    ADD CONSTRAINT identity_sessions_decision_shape CHECK ((decided_by IS NULL) = (decided_at IS NULL)),
    ADD CONSTRAINT identity_sessions_verified_has_record CHECK (state <> 'verified' OR decided_by IS NOT NULL);
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_decision_reason_check,
    ADD CONSTRAINT identity_sessions_decision_reason_check CHECK (decision_reason IN (
        'document_reviewed', 'unreadable', 'expired', 'mismatch', 'suspected_tampering',
        'unsupported_document', 'review_window_closed', 'revoked_by_team', 'account_deleted'));
UPDATE app.identity_sessions SET review_reasons = array_remove(array_remove(review_reasons, 'name_mismatch'), 'name_missing');
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_review_reasons_check,
    ADD CONSTRAINT identity_sessions_review_reasons_check CHECK (review_reasons <@ ARRAY[
        'barcode_unreadable', 'mrz_unreadable', 'mrz_check_failed', 'document_expired',
        'fields_inconsistent', 'quality_low', 'processing_error', 'unsupported_document',
        'under_age']::text[]);
