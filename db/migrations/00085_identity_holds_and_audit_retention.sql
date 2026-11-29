-- +goose Up
-- Legal holds: an admin can keep a session's photos from being deleted while
-- counsel or an investigation needs them. Holds are recorded and audited,
-- and only an admin can set or release one.
-- Audit retention: the worker deletes audit events past a limit, except for
-- held sessions.

ALTER TABLE app.identity_sessions
    ADD COLUMN legal_hold_at     timestamptz,
    ADD COLUMN legal_hold_by     uuid REFERENCES app.accounts(id),
    ADD COLUMN legal_hold_reason text CHECK (legal_hold_reason IS NULL OR length(legal_hold_reason) BETWEEN 1 AND 200),
    ADD CONSTRAINT identity_sessions_hold_shape CHECK (
        (legal_hold_at IS NULL) = (legal_hold_by IS NULL) AND (legal_hold_at IS NULL) = (legal_hold_reason IS NULL));
CREATE INDEX identity_sessions_legal_hold_by_idx ON app.identity_sessions (legal_hold_by);

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_documents_to_delete(batch_size integer)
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
      AND s.legal_hold_at IS NULL
    ORDER BY s.updated_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.identity_set_legal_hold(target_session uuid, hold boolean, reason text)
RETURNS boolean
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    subject uuid;
BEGIN
    IF NOT app.is_admin() THEN
        RAISE EXCEPTION 'only the team can place a legal hold' USING ERRCODE = '42501';
    END IF;
    IF hold AND (reason IS NULL OR length(reason) NOT BETWEEN 1 AND 200) THEN
        RAISE EXCEPTION 'a hold needs a reason' USING ERRCODE = '22023';
    END IF;
    UPDATE app.identity_sessions
    SET legal_hold_at = CASE WHEN hold THEN now() END,
        legal_hold_by = CASE WHEN hold THEN app.current_user_id() END,
        legal_hold_reason = CASE WHEN hold THEN reason END,
        updated_at = now()
    WHERE id = target_session
    RETURNING account_id INTO subject;
    IF subject IS NULL THEN
        RETURN false;
    END IF;
    INSERT INTO app.identity_audit_events (id, session_id, account_id, actor_id, event, detail)
    VALUES (gen_random_uuid(), target_session, subject, app.current_user_id(),
            CASE WHEN hold THEN 'legal_hold_placed' ELSE 'legal_hold_released' END, coalesce(reason, ''));
    RETURN true;
END;
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.identity_purge_audit(keep interval)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    removed integer;
BEGIN
    DELETE FROM app.identity_audit_events e
    WHERE e.created_at < now() - greatest(keep, interval '365 days')
      AND NOT EXISTS (SELECT 1 FROM app.identity_sessions s WHERE s.id = e.session_id AND s.legal_hold_at IS NOT NULL);
    GET DIAGNOSTICS removed = ROW_COUNT;
    RETURN removed;
END;
$$;
-- +goose StatementEnd

CREATE POLICY identity_audit_events_migrator_select ON app.identity_audit_events
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY identity_audit_events_migrator_delete ON app.identity_audit_events
    FOR DELETE TO __MIGRATOR_ROLE__ USING (true);
DROP POLICY identity_audit_events_migrator_insert ON app.identity_audit_events;
CREATE POLICY identity_audit_events_migrator_insert ON app.identity_audit_events
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);

REVOKE ALL ON FUNCTION app.identity_set_legal_hold(uuid, boolean, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.identity_purge_audit(interval) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identity_set_legal_hold(uuid, boolean, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.identity_purge_audit(interval) TO __APP_ROLE__;

-- +goose Down
DROP POLICY identity_audit_events_migrator_insert ON app.identity_audit_events;
CREATE POLICY identity_audit_events_migrator_insert ON app.identity_audit_events
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (actor_id IS NULL);
DROP POLICY identity_audit_events_migrator_delete ON app.identity_audit_events;
DROP POLICY identity_audit_events_migrator_select ON app.identity_audit_events;
DROP FUNCTION app.identity_purge_audit(interval);
DROP FUNCTION app.identity_set_legal_hold(uuid, boolean, text);
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_documents_to_delete(batch_size integer)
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
DROP INDEX app.identity_sessions_legal_hold_by_idx;
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_hold_shape,
    DROP COLUMN legal_hold_reason,
    DROP COLUMN legal_hold_by,
    DROP COLUMN legal_hold_at;
