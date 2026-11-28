-- +goose Up

ALTER TABLE app.identity_verifications
    DROP CONSTRAINT identity_verifications_review_reasons_check,
    ADD CONSTRAINT identity_verifications_review_reasons_check CHECK (
        review_reasons <@ ARRAY['name_changed', 'name_unconfirmed', 'under_age', 'duplicate_identity', 'previously_declined', 'id_unreadable']
    );

ALTER TABLE app.identity_verifications ADD COLUMN rechecked_at timestamptz;

CREATE INDEX identity_verifications_unsettled_idx
    ON app.identity_verifications (rechecked_at NULLS FIRST, created_at)
    WHERE redacted_at IS NULL AND status IN ('created', 'pending', 'needs_review');

-- +goose StatementBegin
CREATE FUNCTION app.identity_verifications_to_recheck(batch_size integer)
RETURNS TABLE (account_id uuid, persona_inquiry_id text, status text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT v.account_id, v.persona_inquiry_id, v.status
    FROM app.identity_verifications v
    WHERE v.redacted_at IS NULL AND v.deletion_requested_at IS NULL
      AND v.status IN ('created', 'pending', 'needs_review')
      AND (
        (v.status <> 'needs_review' AND v.created_at BETWEEN now() - interval '7 days' AND now() - interval '10 minutes')
        OR (v.status = 'needs_review' AND v.created_at > now() - interval '30 days')
      )
      AND (v.rechecked_at IS NULL OR v.rechecked_at < now() - interval '1 hour')
    ORDER BY v.rechecked_at NULLS FIRST, v.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_identity_verification_rechecked(target_inquiry text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.identity_verifications v
    SET rechecked_at = now()
    WHERE v.persona_inquiry_id = target_inquiry
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.persona_held_identity_checks(batch_size integer)
RETURNS TABLE (verification_id uuid, account_id uuid, persona_inquiry_id text, marked_at timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT v.id, v.account_id, v.persona_inquiry_id, COALESCE(v.last_event_at, v.updated_at)
    FROM app.identity_verifications v
    WHERE app.is_admin() AND v.status = 'needs_review'
      AND v.redacted_at IS NULL AND v.deletion_requested_at IS NULL
    ORDER BY COALESCE(v.last_event_at, v.updated_at), v.id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.queue_persona_review_alerts()
RETURNS TABLE (account_id uuid, booking_id uuid, kind text, title text, body text, for_team boolean)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
BEGIN
    RETURN QUERY
    WITH waiting AS (
        SELECT v.id, v.account_id
        FROM app.identity_verifications v
        WHERE v.status = 'needs_review' AND v.redacted_at IS NULL AND v.deletion_requested_at IS NULL
          AND COALESCE(v.last_event_at, v.updated_at) > now() - interval '30 days'
    ),
    inserted AS (
        INSERT INTO app.notifications (id, account_id, booking_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), alert.account_id, NULL, alert.kind, alert.event_key, alert.for_team, alert.title, alert.body
        FROM (
            SELECT w.account_id, 'identity_in_review' AS kind, 'identity_in_review:' || w.id AS event_key, false AS for_team,
                   'We are checking your ID' AS title, 'Our team needs a closer look at your latest ID check.' AS body
            FROM waiting w
            UNION ALL
            SELECT a.account_id, 'identity_review', 'identity_review:persona:' || w.id, true,
                   'Persona flagged an ID check', 'Decide it in Persona. It is listed on the ID review page.'
            FROM waiting w
            CROSS JOIN app.admin_accounts a
            WHERE a.account_id <> w.account_id
        ) alert
        ON CONFLICT DO NOTHING
        RETURNING account_id, booking_id, kind, title, body, for_team
    )
    SELECT i.account_id, i.booking_id, i.kind, i.title, i.body, i.for_team FROM inserted i;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.identity_verifications_to_recheck(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_identity_verification_rechecked(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.persona_held_identity_checks(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.queue_persona_review_alerts() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identity_verifications_to_recheck(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_identity_verification_rechecked(text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.persona_held_identity_checks(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.queue_persona_review_alerts() TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.queue_persona_review_alerts();
DROP FUNCTION app.persona_held_identity_checks(integer);
DROP FUNCTION app.mark_identity_verification_rechecked(text);
DROP FUNCTION app.identity_verifications_to_recheck(integer);

DROP INDEX app.identity_verifications_unsettled_idx;

ALTER TABLE app.identity_verifications DROP COLUMN rechecked_at;

UPDATE app.identity_verifications
SET review_reasons = array_replace(review_reasons, 'id_unreadable', 'name_unconfirmed')
WHERE 'id_unreadable' = ANY (review_reasons);

ALTER TABLE app.identity_verifications
    DROP CONSTRAINT identity_verifications_review_reasons_check,
    ADD CONSTRAINT identity_verifications_review_reasons_check CHECK (
        review_reasons <@ ARRAY['name_changed', 'name_unconfirmed', 'under_age', 'duplicate_identity', 'previously_declined']
    );
