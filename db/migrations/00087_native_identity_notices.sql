-- +goose Up
-- Notices for the native ID check, in the same style as the vendor ones:
--   * the person, when their check goes to a reviewer (identity_in_review);
--   * every admin except the subject, so checks don't wait unseen
--     (native_id_review, links to /admin/identity);
--   * the person, after a decision (native_id_result).
-- Each notice has an event key, so it's sent once. Only recent sessions are
-- considered, so turning this on doesn't flood old accounts.

ALTER TABLE app.notifications
    DROP CONSTRAINT notifications_subject,
    ADD CONSTRAINT notifications_subject CHECK (
        booking_id IS NOT NULL OR listing_id IS NOT NULL
        OR kind = ANY (ARRAY['id_expiring', 'identity_in_review', 'identity_review',
                             'native_id_review', 'native_id_result']));

-- +goose StatementBegin
CREATE FUNCTION app.queue_native_identity_alerts()
RETURNS TABLE (account_id uuid, booking_id uuid, kind text, title text, body text, for_team boolean)
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    RETURN QUERY
    WITH wanted (account_id, kind, event_key, for_team, title, body) AS (
        SELECT s.account_id, 'identity_in_review', 'native_in_review:' || s.id, false,
               'We are checking your ID',
               'A BetterGuest team member will look at your photos, usually within a day.'
        FROM app.identity_sessions s
        WHERE s.state = 'manual_review' AND s.submitted_at > now() - interval '7 days'
        UNION ALL
        SELECT a.account_id, 'native_id_review', 'native_review:' || s.id, true,
               'An ID check needs review',
               'A BetterGuest ID check is waiting for the team.'
        FROM app.identity_sessions s
        CROSS JOIN app.admin_accounts a
        WHERE s.state = 'manual_review' AND s.submitted_at > now() - interval '7 days'
          AND a.account_id <> s.account_id
        UNION ALL
        SELECT s.account_id, 'native_id_result', 'native_result:' || s.id || ':' || s.state, false,
               CASE WHEN s.state = 'verified' THEN 'Your ID was reviewed' ELSE 'We couldn''t accept your ID' END,
               CASE WHEN s.state = 'verified'
                    THEN 'A BetterGuest team member reviewed your ID. Your photos have been deleted.'
                    ELSE 'Open BetterGuest to see why and try again. Your photos are deleted.' END
        FROM app.identity_sessions s
        WHERE s.state IN ('verified', 'rejected') AND s.decided_at > now() - interval '3 days'
          AND s.decision_reason IS DISTINCT FROM 'account_deleted'
    ),
    inserted AS (
        INSERT INTO app.notifications (id, account_id, booking_id, listing_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), w.account_id, NULL, NULL, w.kind, w.event_key, w.for_team, w.title, w.body
        FROM wanted w
        WHERE NOT app.account_is_deleted(w.account_id)
        ON CONFLICT DO NOTHING
        RETURNING app.notifications.account_id, app.notifications.booking_id, app.notifications.kind,
                  app.notifications.title, app.notifications.body, app.notifications.for_team
    )
    SELECT i.account_id, i.booking_id, i.kind, i.title, i.body, i.for_team FROM inserted i;
END;
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.queue_native_identity_alerts() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.queue_native_identity_alerts() TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.queue_native_identity_alerts();
DELETE FROM app.notifications WHERE kind IN ('native_id_review', 'native_id_result') AND booking_id IS NULL AND listing_id IS NULL;
ALTER TABLE app.notifications
    DROP CONSTRAINT notifications_subject,
    ADD CONSTRAINT notifications_subject CHECK (
        booking_id IS NOT NULL OR listing_id IS NOT NULL
        OR kind = ANY (ARRAY['id_expiring', 'identity_in_review', 'identity_review']));
