-- +goose Up
-- Email the native ID check's notices. They were only shown in the app:
--   * native_id_review: every admin, when a check is waiting for review;
--   * native_id_result: the person, once their ID is accepted or turned down.
-- (identity_in_review, "we are checking your ID", was already emailed.)
-- The result notice also stops saying a team member looked at an ID that the
-- automatic check accepted.

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.notifications_awaiting_email(batch_size integer)
RETURNS TABLE (
    notification_id uuid,
    account_id uuid,
    booking_id uuid,
    kind text,
    title text,
    body text,
    for_team boolean,
    team_email text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT n.id, n.account_id, n.booking_id, n.kind, n.title, n.body, n.for_team,
           CASE WHEN n.for_team THEN a.email END
    FROM app.notifications n
    LEFT JOIN app.admin_accounts a ON a.account_id = n.account_id
    WHERE n.emailed_at IS NULL
      AND n.email_attempts < 5
      AND n.created_at > now() - interval '3 days'
      AND n.kind IN ('report_filed', 'report_received', 'problem_reported', 'problem_resolved',
                     'listing_paused', 'listing_unpaused',
                     'id_expiring', 'identity_in_review', 'identity_review',
                     'native_id_review', 'native_id_result',
                     'user_report_filed', 'payment_disputed',
                     'refund_failed', 'refund_outside_app')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.queue_native_identity_alerts()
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
               CASE WHEN s.state = 'verified' THEN 'Your ID was accepted' ELSE 'We couldn''t accept your ID' END,
               CASE WHEN s.state = 'verified' AND s.decision_reason = 'auto_checked'
                    THEN 'Your ID checked out. Your photos have been deleted.'
                    WHEN s.state = 'verified'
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

-- +goose Down
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.notifications_awaiting_email(batch_size integer)
RETURNS TABLE (
    notification_id uuid,
    account_id uuid,
    booking_id uuid,
    kind text,
    title text,
    body text,
    for_team boolean,
    team_email text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT n.id, n.account_id, n.booking_id, n.kind, n.title, n.body, n.for_team,
           CASE WHEN n.for_team THEN a.email END
    FROM app.notifications n
    LEFT JOIN app.admin_accounts a ON a.account_id = n.account_id
    WHERE n.emailed_at IS NULL
      AND n.email_attempts < 5
      AND n.created_at > now() - interval '3 days'
      AND n.kind IN ('report_filed', 'report_received', 'problem_reported', 'problem_resolved',
                     'listing_paused', 'listing_unpaused',
                     'id_expiring', 'identity_in_review', 'identity_review',
                     'user_report_filed', 'payment_disputed',
                     'refund_failed', 'refund_outside_app')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.queue_native_identity_alerts()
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
