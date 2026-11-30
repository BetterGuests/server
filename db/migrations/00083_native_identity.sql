-- +goose Up
-- Native identity check (docs/identity/ARCHITECTURE.md). Sessions, phone
-- handoff tokens, document metadata and an audit trail. Document images live
-- in a private bucket; only their keys and capture-quality numbers are here.
-- No document fields (name, number, birth date) are stored.

CREATE TABLE app.identity_sessions (
    id                uuid PRIMARY KEY,
    account_id        uuid NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    state             text NOT NULL CHECK (state IN (
        'awaiting_document', 'document_received', 'processing', 'manual_review',
        'verified', 'rejected', 'expired', 'cancelled', 'revoked')),
    document_type     text CHECK (document_type IN ('drivers_license', 'state_id', 'passport')),
    policy_version    text NOT NULL CHECK (length(policy_version) BETWEEN 1 AND 40),
    consented_at      timestamptz NOT NULL,
    expires_at        timestamptz NOT NULL,
    submitted_at      timestamptz,
    assurance         text NOT NULL DEFAULT 'none' CHECK (assurance IN (
        'none', 'document_received', 'document_readable', 'format_validated')),
    signals           jsonb NOT NULL DEFAULT '{}'::jsonb
        CHECK (jsonb_typeof(signals) = 'object' AND length(signals::text) <= 4000),
    issuing_country   text CHECK (issuing_country ~ '^[A-Z]{3}$'),
    issuing_region    text CHECK (issuing_region ~ '^[A-Z]{2}$'),
    document_expires_month date,
    review_reasons    text[] NOT NULL DEFAULT '{}' CHECK (review_reasons <@ ARRAY[
        'barcode_unreadable', 'mrz_unreadable', 'mrz_check_failed', 'document_expired',
        'fields_inconsistent', 'quality_low', 'processing_error', 'unsupported_document']::text[]),
    decided_by        uuid REFERENCES app.accounts(id),
    decided_at        timestamptz,
    decision_reason   text CHECK (decision_reason IN (
        'document_reviewed', 'unreadable', 'expired', 'mismatch', 'suspected_tampering',
        'unsupported_document', 'review_window_closed', 'revoked_by_team', 'account_deleted')),
    verification_id   uuid REFERENCES app.identity_verifications(id),
    documents_deleted_at timestamptz,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT identity_sessions_decision_shape CHECK ((decided_by IS NULL) = (decided_at IS NULL)),
    CONSTRAINT identity_sessions_verified_has_record CHECK (state <> 'verified' OR decided_by IS NOT NULL)
);

CREATE INDEX identity_sessions_account_id_idx ON app.identity_sessions (account_id, created_at DESC);
CREATE INDEX identity_sessions_decided_by_idx ON app.identity_sessions (decided_by);
CREATE INDEX identity_sessions_verification_id_idx ON app.identity_sessions (verification_id);
CREATE INDEX identity_sessions_review_queue_idx ON app.identity_sessions (submitted_at) WHERE state = 'manual_review';
CREATE INDEX identity_sessions_open_expiry_idx ON app.identity_sessions (expires_at)
    WHERE state IN ('awaiting_document', 'document_received');
-- One open session per account, so two tabs can't race each other.
CREATE UNIQUE INDEX identity_sessions_one_open_idx ON app.identity_sessions (account_id)
    WHERE state IN ('awaiting_document', 'document_received', 'processing', 'manual_review');

CREATE TABLE app.identity_handoffs (
    session_id  uuid PRIMARY KEY REFERENCES app.identity_sessions(id) ON DELETE CASCADE,
    account_id  uuid NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    token_hash  bytea NOT NULL UNIQUE CHECK (octet_length(token_hash) = 32),
    expires_at  timestamptz NOT NULL,
    used_at     timestamptz,
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX identity_handoffs_account_id_idx ON app.identity_handoffs (account_id);

CREATE TABLE app.identity_documents (
    id          uuid PRIMARY KEY,
    session_id  uuid NOT NULL REFERENCES app.identity_sessions(id) ON DELETE CASCADE,
    account_id  uuid NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    side        text NOT NULL CHECK (side IN ('front', 'back', 'passport')),
    object_key  text NOT NULL UNIQUE CHECK (object_key ~ '^identity/[0-9a-f-]{36}/[0-9a-f-]{36}\.jpg$'),
    size_bytes  integer NOT NULL CHECK (size_bytes BETWEEN 1 AND 12582912),
    width       integer NOT NULL CHECK (width BETWEEN 1 AND 10000),
    height      integer NOT NULL CHECK (height BETWEEN 1 AND 10000),
    quality     jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(quality) = 'object' AND length(quality::text) <= 1000),
    created_at  timestamptz NOT NULL DEFAULT now(),
    deleted_at  timestamptz,
    UNIQUE (session_id, side)
);
CREATE INDEX identity_documents_account_id_idx ON app.identity_documents (account_id);
CREATE INDEX identity_documents_pending_delete_idx ON app.identity_documents (session_id) WHERE deleted_at IS NULL;

CREATE TABLE app.identity_audit_events (
    id          uuid PRIMARY KEY,
    session_id  uuid REFERENCES app.identity_sessions(id) ON DELETE SET NULL,
    account_id  uuid REFERENCES app.accounts(id) ON DELETE SET NULL,
    actor_id    uuid REFERENCES app.accounts(id) ON DELETE SET NULL,
    event       text NOT NULL CHECK (event ~ '^[a-z_]{3,40}$'),
    detail      text NOT NULL DEFAULT '' CHECK (length(detail) <= 200),
    created_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX identity_audit_events_session_id_idx ON app.identity_audit_events (session_id, created_at);
CREATE INDEX identity_audit_events_account_id_idx ON app.identity_audit_events (account_id);
CREATE INDEX identity_audit_events_actor_id_idx ON app.identity_audit_events (actor_id);

ALTER TABLE app.identity_sessions ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.identity_sessions FORCE ROW LEVEL SECURITY;
ALTER TABLE app.identity_handoffs ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.identity_handoffs FORCE ROW LEVEL SECURITY;
ALTER TABLE app.identity_documents ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.identity_documents FORCE ROW LEVEL SECURITY;
ALTER TABLE app.identity_audit_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.identity_audit_events FORCE ROW LEVEL SECURITY;

-- Sessions: a person sees and moves their own session, but can never write
-- verified or revoked, a decision, or the verification record. Only an admin
-- who isn't the subject can decide.
CREATE POLICY identity_sessions_select ON app.identity_sessions
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id() OR app.is_admin());

CREATE POLICY identity_sessions_insert ON app.identity_sessions
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        account_id = app.current_user_id() AND state = 'awaiting_document'
        AND assurance = 'none' AND decided_by IS NULL AND verification_id IS NULL
    );

CREATE POLICY identity_sessions_update_own ON app.identity_sessions
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id()
        AND state IN ('awaiting_document', 'document_received', 'processing'))
    WITH CHECK (account_id = app.current_user_id()
        AND state IN ('awaiting_document', 'document_received', 'processing', 'manual_review',
                      'rejected', 'cancelled', 'expired')
        AND decided_by IS NULL AND verification_id IS NULL);

CREATE POLICY identity_sessions_decide ON app.identity_sessions
    FOR UPDATE TO __APP_ROLE__
    USING (app.is_admin() AND account_id <> app.current_user_id()
        AND state IN ('manual_review', 'verified'))
    WITH CHECK (app.is_admin() AND account_id <> app.current_user_id()
        AND state IN ('verified', 'rejected', 'revoked')
        AND decided_by = app.current_user_id());

CREATE POLICY identity_sessions_migrator_select ON app.identity_sessions
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY identity_sessions_migrator_update ON app.identity_sessions
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (state <> 'verified' OR decided_by IS NOT NULL);

CREATE POLICY identity_handoffs_own ON app.identity_handoffs
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id());
CREATE POLICY identity_handoffs_insert ON app.identity_handoffs
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND used_at IS NULL AND EXISTS (
        SELECT 1 FROM app.identity_sessions s
        WHERE s.id = identity_handoffs.session_id AND s.account_id = app.current_user_id()));
CREATE POLICY identity_handoffs_use ON app.identity_handoffs
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id() AND used_at IS NULL)
    WITH CHECK (account_id = app.current_user_id());

CREATE POLICY identity_documents_select ON app.identity_documents
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id() OR app.is_admin());
CREATE POLICY identity_documents_insert ON app.identity_documents
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND deleted_at IS NULL AND EXISTS (
        SELECT 1 FROM app.identity_sessions s
        WHERE s.id = identity_documents.session_id AND s.account_id = app.current_user_id()
          AND s.state IN ('awaiting_document', 'document_received')));
CREATE POLICY identity_documents_replace ON app.identity_documents
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id() AND deleted_at IS NULL AND EXISTS (
        SELECT 1 FROM app.identity_sessions s
        WHERE s.id = identity_documents.session_id
          AND s.state IN ('awaiting_document', 'document_received')))
    WITH CHECK (account_id = app.current_user_id());
CREATE POLICY identity_documents_migrator_select ON app.identity_documents
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY identity_documents_migrator_update ON app.identity_documents
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY identity_audit_events_insert ON app.identity_audit_events
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (actor_id = app.current_user_id());
CREATE POLICY identity_audit_events_select ON app.identity_audit_events
    FOR SELECT TO __APP_ROLE__ USING (app.is_admin());
CREATE POLICY identity_audit_events_migrator_insert ON app.identity_audit_events
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (actor_id IS NULL);

-- A native approval writes the same identity_verifications row every other
-- check uses, so existing "passed" checks keep working.
CREATE POLICY identity_verifications_migrator_insert_native ON app.identity_verifications
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (persona_inquiry_id LIKE 'native\_%');

GRANT SELECT, INSERT ON app.identity_sessions TO __APP_ROLE__;
GRANT UPDATE (state, document_type, expires_at, submitted_at, assurance, signals, issuing_country,
              issuing_region, document_expires_month, review_reasons, decided_by, decided_at,
              decision_reason, updated_at) ON app.identity_sessions TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.identity_handoffs TO __APP_ROLE__;
GRANT UPDATE (used_at) ON app.identity_handoffs TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.identity_documents TO __APP_ROLE__;
GRANT UPDATE (object_key, size_bytes, width, height, quality, created_at) ON app.identity_documents TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.identity_audit_events TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_native_verification(target_session uuid)
RETURNS uuid
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    decided app.identity_sessions%ROWTYPE;
    record_id uuid := gen_random_uuid();
BEGIN
    IF NOT app.is_admin() THEN
        RAISE EXCEPTION 'only the team can record a verification' USING ERRCODE = '42501';
    END IF;
    SELECT * INTO decided FROM app.identity_sessions s WHERE s.id = target_session FOR UPDATE;
    IF NOT FOUND OR decided.state <> 'verified' OR decided.verification_id IS NOT NULL
       OR decided.decided_by IS DISTINCT FROM app.current_user_id()
       OR decided.account_id = app.current_user_id() THEN
        RAISE EXCEPTION 'session is not an approved native check' USING ERRCODE = '42501';
    END IF;
    INSERT INTO app.identity_verifications
        (id, account_id, persona_inquiry_id, status, review_state, reviewed_by, reviewed_at, created_at, updated_at)
    VALUES (record_id, decided.account_id, 'native_' || replace(decided.id::text, '-', ''), 'completed',
            'cleared', decided.decided_by, decided.decided_at, now(), now());
    UPDATE app.identity_sessions SET verification_id = record_id, updated_at = now() WHERE id = decided.id;
    RETURN record_id;
END;
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.revoke_native_verification(target_session uuid)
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

-- Worker: expire unfinished sessions, close reviews nobody decided within
-- the retention limit, and close every open session of a deleted account
-- (account deletion is soft, so FK cascades don't fire), so their documents
-- can be deleted.
-- +goose StatementBegin
CREATE FUNCTION app.identity_close_stale_sessions(review_limit interval)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    expired integer;
    closed integer;
BEGIN
    UPDATE app.identity_sessions SET state = 'expired', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND expires_at <= now();
    GET DIAGNOSTICS expired = ROW_COUNT;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'review_window_closed', updated_at = now()
    WHERE state IN ('manual_review', 'processing') AND submitted_at <= now() - least(review_limit, interval '90 days');
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions SET state = 'cancelled', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'account_deleted', updated_at = now()
    WHERE state IN ('processing', 'manual_review') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    RETURN expired + closed;
END;
$$;
-- +goose StatementEnd

-- Documents whose session is finished (decided, expired, cancelled).
-- +goose StatementBegin
CREATE FUNCTION app.identity_documents_to_delete(batch_size integer)
RETURNS TABLE (document_id uuid, session_id uuid, object_key text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT d.id, d.session_id, d.object_key
    FROM app.identity_documents d
    JOIN app.identity_sessions s ON s.id = d.session_id
    WHERE d.deleted_at IS NULL
      AND s.state IN ('verified', 'rejected', 'expired', 'cancelled', 'revoked')
    ORDER BY s.updated_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_identity_document_deleted(target_document uuid)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    owning_session uuid;
BEGIN
    UPDATE app.identity_documents SET deleted_at = now()
    WHERE id = target_document AND deleted_at IS NULL
    RETURNING session_id INTO owning_session;
    IF owning_session IS NULL THEN
        RETURN;
    END IF;
    INSERT INTO app.identity_audit_events (id, session_id, event)
    VALUES (gen_random_uuid(), owning_session, 'document_deleted');
    UPDATE app.identity_sessions s SET documents_deleted_at = now()
    WHERE s.id = owning_session AND s.documents_deleted_at IS NULL
      AND NOT EXISTS (SELECT 1 FROM app.identity_documents d WHERE d.session_id = s.id AND d.deleted_at IS NULL);
END;
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_native_verification(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.revoke_native_verification(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.identity_close_stale_sessions(interval) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.identity_documents_to_delete(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_identity_document_deleted(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_native_verification(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.revoke_native_verification(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.identity_close_stale_sessions(interval) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.identity_documents_to_delete(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_identity_document_deleted(uuid) TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.mark_identity_document_deleted(uuid);
DROP FUNCTION app.identity_documents_to_delete(integer);
DROP FUNCTION app.identity_close_stale_sessions(interval);
DROP FUNCTION app.revoke_native_verification(uuid);
DROP FUNCTION app.record_native_verification(uuid);
DROP POLICY identity_verifications_migrator_insert_native ON app.identity_verifications;
DROP TABLE app.identity_audit_events;
DROP TABLE app.identity_documents;
DROP TABLE app.identity_handoffs;
DROP TABLE app.identity_sessions;
