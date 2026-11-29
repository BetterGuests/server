-- +goose Up

ALTER TABLE app.email_preferences
    ADD COLUMN marketing boolean NOT NULL DEFAULT false,
    ADD COLUMN marketing_opted_in_at timestamptz,
    ADD COLUMN picks_tried_at timestamptz,
    ADD COLUMN picks_sent_at timestamptz;

CREATE POLICY email_preferences_insert ON app.email_preferences
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id());
CREATE POLICY email_preferences_update ON app.email_preferences
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id())
    WITH CHECK (account_id = app.current_user_id());

GRANT INSERT, UPDATE ON app.email_preferences TO __APP_ROLE__;

CREATE TABLE app.member_interests (
    id         uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    account_id uuid NOT NULL REFERENCES app.email_preferences(account_id) ON DELETE CASCADE,
    kind       text NOT NULL CHECK (kind IN ('search', 'view')),
    subject    text NOT NULL CHECK (length(subject) BETWEEN 1 AND 120),
    seen_at    timestamptz NOT NULL DEFAULT now(),
    UNIQUE (account_id, kind, subject)
);

ALTER TABLE app.member_interests ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.member_interests FORCE ROW LEVEL SECURITY;

CREATE POLICY member_interests_own ON app.member_interests
    FOR ALL TO __APP_ROLE__
    USING (account_id = app.current_user_id())
    WITH CHECK (account_id = app.current_user_id());
CREATE POLICY member_interests_migrator ON app.member_interests
    FOR ALL TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON app.member_interests TO __APP_ROLE__;

ALTER TABLE app.notifications NO FORCE ROW LEVEL SECURITY;

UPDATE app.notifications
SET emailed_at = now()
WHERE emailed_at IS NULL
  AND kind IN ('arrival_guide_needed', 'arrival_ready', 'check_out_reminder', 'review_published',
               'payout_sent', 'payout_setup_needed', 'payout_on_hold', 'cashback_paid', 'cashback_earned');

ALTER TABLE app.notifications FORCE ROW LEVEL SECURITY;

-- +goose StatementBegin
CREATE FUNCTION app.picks_due(batch_size integer)
RETURNS TABLE (
    account_id uuid,
    unsubscribe_token uuid,
    listing_id uuid,
    listing_title text,
    city text,
    region text,
    nightly_price_cents integer,
    currency text,
    has_photo boolean
)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
BEGIN
    DELETE FROM app.member_interests i WHERE i.seen_at < now() - interval '90 days';

    RETURN QUERY
    WITH wanted AS (
        SELECT p.account_id, i.kind, i.seen_at,
               CASE
                   WHEN i.kind = 'search' THEN lower(btrim(split_part(i.subject, ',', 1)))
                   ELSE (SELECT lower(btrim(v.city)) FROM app.listings v WHERE v.id::text = i.subject)
               END AS place
        FROM app.email_preferences p
        JOIN app.member_interests i ON i.account_id = p.account_id
        WHERE p.marketing
          AND i.seen_at > greatest(COALESCE(p.picks_sent_at, '-infinity'), now() - interval '14 days')
          AND i.seen_at < now() - interval '6 hours'
          AND (p.picks_sent_at IS NULL OR p.picks_sent_at < now() - interval '7 days')
          AND (p.picks_tried_at IS NULL OR p.picks_tried_at < now() - interval '1 day')
          AND NOT EXISTS (
              SELECT 1 FROM app.account_bans x WHERE x.account_id = p.account_id AND x.lifted_at IS NULL
          )
    ),
    matched AS (
        SELECT w.account_id, l.id AS listing_id, max(w.seen_at) AS seen_at
        FROM wanted w
        JOIN app.listings l ON lower(btrim(l.city)) = w.place
        WHERE l.status = 'published'
          AND l.nightly_price_cents IS NOT NULL
          AND l.host_id <> w.account_id
          AND NOT EXISTS (
              SELECT 1 FROM app.bookings b WHERE b.listing_id = l.id AND b.guest_id = w.account_id
          )
        GROUP BY w.account_id, l.id
    ),
    chosen AS (
        SELECT m.account_id
        FROM matched m
        GROUP BY m.account_id
        ORDER BY max(m.seen_at), m.account_id
        LIMIT least(greatest(batch_size, 1), 50)
    ),
    ranked AS (
        SELECT m.account_id, m.listing_id,
               row_number() OVER (
                   PARTITION BY m.account_id ORDER BY m.seen_at DESC, l.rating_count DESC, m.listing_id
               ) AS place_in_list
        FROM matched m
        JOIN chosen c ON c.account_id = m.account_id
        JOIN app.listings l ON l.id = m.listing_id
    )
    SELECT r.account_id, p.unsubscribe_token, l.id, l.title::text, COALESCE(l.city, '')::text,
           COALESCE(l.region, '')::text, l.nightly_price_cents, l.currency::text,
           EXISTS (SELECT 1 FROM app.listing_photos f WHERE f.listing_id = l.id)
    FROM ranked r
    JOIN app.email_preferences p ON p.account_id = r.account_id
    JOIN app.listings l ON l.id = r.listing_id
    WHERE r.place_in_list <= 4
    ORDER BY r.account_id, r.place_in_list;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.record_picks_attempt(recipient uuid, delivered boolean)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.email_preferences p
    SET picks_tried_at = now(),
        picks_sent_at = CASE WHEN delivered THEN now() ELSE p.picks_sent_at END
    WHERE p.account_id = recipient
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.unsubscribe_email(token uuid, category text)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF category NOT IN ('reminders', 'messages', 'picks') THEN
        RETURN false;
    END IF;
    UPDATE app.email_preferences p
    SET reminders = p.reminders AND category <> 'reminders',
        messages = p.messages AND category <> 'messages',
        marketing = p.marketing AND category <> 'picks',
        updated_at = now()
    WHERE p.unsubscribe_token = token;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    IF category = 'picks' THEN
        DELETE FROM app.member_interests i
        USING app.email_preferences p
        WHERE p.unsubscribe_token = token AND i.account_id = p.account_id;
    END IF;
    RETURN true;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.member_emails_awaiting(batch_size integer)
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
    ORDER BY due.email_attempts, due.created_at
    LIMIT least(greatest(batch_size, 1), 200);
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.picks_due(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.record_picks_attempt(uuid, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.picks_due(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.record_picks_attempt(uuid, boolean) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.member_emails_awaiting(batch_size integer)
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
    WHERE n.emailed_at IS NULL AND n.kind IN ('review_invite', 'photos_waiting', 'photo_retake')
    ON CONFLICT DO NOTHING;

    RETURN QUERY
    SELECT due.email_id, due.account_id, due.booking_id, due.conversation_id, due.kind, due.title, due.body,
           due.category, due.unsubscribe_token, due.as_host
    FROM (
        SELECT n.id AS email_id, n.account_id, n.booking_id, NULL::uuid AS conversation_id, n.kind, n.title, n.body,
               CASE WHEN n.kind IN ('review_invite', 'photos_waiting', 'photo_retake') THEN 'reminders' ELSE '' END AS category,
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
              n.kind IN ('booking_requested', 'booking_confirmed', 'booking_declined', 'booking_cancelled', 'booking_expired')
              OR (n.kind IN ('review_invite', 'photos_waiting', 'photo_retake') AND p.reminders)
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
    ORDER BY due.email_attempts, due.created_at
    LIMIT least(greatest(batch_size, 1), 200);
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.unsubscribe_email(token uuid, category text)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF category NOT IN ('reminders', 'messages') THEN
        RETURN false;
    END IF;
    UPDATE app.email_preferences p
    SET reminders = p.reminders AND category <> 'reminders',
        messages = p.messages AND category <> 'messages',
        updated_at = now()
    WHERE p.unsubscribe_token = token;
    RETURN FOUND;
END
$$;
-- +goose StatementEnd

DROP FUNCTION app.record_picks_attempt(uuid, boolean);
DROP FUNCTION app.picks_due(integer);
DROP TABLE app.member_interests;
DROP POLICY email_preferences_update ON app.email_preferences;
DROP POLICY email_preferences_insert ON app.email_preferences;
REVOKE INSERT, UPDATE ON app.email_preferences FROM __APP_ROLE__;
ALTER TABLE app.email_preferences
    DROP COLUMN marketing,
    DROP COLUMN marketing_opted_in_at,
    DROP COLUMN picks_tried_at,
    DROP COLUMN picks_sent_at;
