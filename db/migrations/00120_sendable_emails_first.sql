-- +goose Up

-- +goose StatementBegin
CREATE FUNCTION app.member_emails_awaiting(batch_size integer, include_categorized boolean)
RETURNS TABLE (
    email_id uuid,
    account_id uuid,
    booking_id uuid,
    conversation_id uuid,
    kind text,
    title text,
    body text,
    category text,
    unsubscribe_token uuid,
    as_host boolean
)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
BEGIN
    INSERT INTO app.message_emails (conversation_id, recipient_id, first_unread_at)
    SELECT side.conversation_id, side.recipient_id, min(m.created_at)
    FROM (
        SELECT c.id AS conversation_id, c.guest_id AS recipient_id, c.guest_read_at AS read_at FROM app.conversations c
        UNION ALL
        SELECT c.id, c.host_id, c.host_read_at FROM app.conversations c
    ) side
    JOIN app.messages m ON m.conversation_id = side.conversation_id
        AND m.sender_id IS NOT NULL AND m.sender_id <> side.recipient_id AND NOT m.automatic
        AND m.created_at > COALESCE(side.read_at, '-infinity')
    GROUP BY side.conversation_id, side.recipient_id
    HAVING min(m.created_at) BETWEEN now() - interval '1 day' AND now() - interval '5 minutes'
    ON CONFLICT DO NOTHING;

    INSERT INTO app.email_preferences (account_id)
    SELECT e.recipient_id FROM app.message_emails e WHERE e.emailed_at IS NULL
    UNION
    SELECT n.account_id FROM app.notifications n
    WHERE n.emailed_at IS NULL AND n.kind IN ('review_invite', 'photos_waiting', 'photo_retake', 'check_out_reminder', 'review_published')
    ON CONFLICT DO NOTHING;

    RETURN QUERY
    SELECT due.email_id, due.account_id, due.booking_id, due.conversation_id, due.kind, due.title, due.body,
           due.category, due.unsubscribe_token, due.as_host
    FROM (
        SELECT n.id AS email_id, n.account_id, n.booking_id, NULL::uuid AS conversation_id, n.kind, n.title, n.body,
               CASE WHEN n.kind IN ('review_invite', 'photos_waiting', 'photo_retake', 'check_out_reminder', 'review_published') THEN 'reminders' ELSE '' END AS category,
               p.unsubscribe_token,
               COALESCE(l.host_id = n.account_id, false) AS as_host,
               n.email_attempts, n.created_at
        FROM app.notifications n
        LEFT JOIN app.bookings b ON b.id = n.booking_id
        LEFT JOIN app.listings l ON l.id = b.listing_id
        LEFT JOIN app.email_preferences p ON p.account_id = n.account_id
        WHERE n.emailed_at IS NULL
          AND n.email_attempts < 5
          AND n.created_at > now() - interval '3 days'
          AND NOT n.for_team
          AND (
              n.kind IN ('booking_requested', 'booking_confirmed', 'booking_declined', 'booking_cancelled', 'booking_expired',
                         'arrival_ready', 'arrival_guide_needed',
                         'payout_sent', 'payout_setup_needed', 'payout_on_hold', 'cashback_paid', 'cashback_earned')
              OR (n.kind IN ('review_invite', 'photos_waiting', 'photo_retake', 'check_out_reminder', 'review_published') AND p.reminders)
          )
        UNION ALL
        SELECT e.id, e.recipient_id, NULL::uuid, e.conversation_id, 'new_message',
               left('New message from ' || sender.name, 120),
               left(sender.name || ' sent you a message about ' || l.title || '.', 500),
               'messages', p.unsubscribe_token, c.host_id = e.recipient_id,
               e.email_attempts, e.created_at
        FROM app.message_emails e
        JOIN app.conversations c ON c.id = e.conversation_id
        JOIN app.listings l ON l.id = c.listing_id
        JOIN app.email_preferences p ON p.account_id = e.recipient_id AND p.messages
        CROSS JOIN LATERAL (
            SELECT CASE
                WHEN c.host_id = e.recipient_id
                    THEN COALESCE((SELECT a.display_name FROM app.account_names a WHERE a.account_id = c.guest_id), 'Your guest')
                ELSE COALESCE(NULLIF(l.host_name, ''), 'Your host')
            END AS name
        ) sender
        WHERE e.emailed_at IS NULL
          AND e.email_attempts < 5
          AND e.created_at > now() - interval '3 days'
          AND COALESCE(CASE WHEN c.host_id = e.recipient_id THEN c.host_read_at ELSE c.guest_read_at END, '-infinity') < e.first_unread_at
    ) due
    WHERE include_categorized OR due.category = ''
    ORDER BY due.email_attempts, due.created_at
    LIMIT least(greatest(batch_size, 1), 200);
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.member_emails_awaiting(integer, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.member_emails_awaiting(integer, boolean) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.member_emails_awaiting(integer, boolean);
