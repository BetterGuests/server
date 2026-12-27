-- +goose Up

CREATE TABLE app.relay_addresses (
    address          text        PRIMARY KEY CHECK (length(address) BETWEEN 3 AND 320 AND address = lower(btrim(address))),
    listing_id       uuid        NOT NULL REFERENCES app.listings (id),
    host_id          uuid        NOT NULL REFERENCES app.accounts (id),
    guest_id         uuid        NOT NULL REFERENCES app.accounts (id),
    starts_on        date        NOT NULL,
    ends_on          date        NOT NULL CHECK (ends_on > starts_on),
    created_at       timestamptz NOT NULL DEFAULT now(),
    reply_to         text        CHECK (length(reply_to) BETWEEN 3 AND 320),
    reply_subject    text        CHECK (length(reply_subject) <= 500),
    reply_message_id text        CHECK (length(reply_message_id) <= 1000),
    changed_at       timestamptz,
    UNIQUE (guest_id, listing_id, starts_on, ends_on)
);

CREATE INDEX relay_addresses_listing_idx ON app.relay_addresses (listing_id);
CREATE INDEX relay_addresses_host_idx ON app.relay_addresses (host_id);

CREATE TABLE app.relay_incoming (
    email_id    text        NOT NULL CHECK (length(email_id) BETWEEN 1 AND 200),
    address     text        NOT NULL REFERENCES app.relay_addresses (address) ON DELETE CASCADE,
    received_at timestamptz NOT NULL DEFAULT now(),
    next_try_at timestamptz NOT NULL DEFAULT now(),
    attempts    integer     NOT NULL DEFAULT 0,
    done_at     timestamptz,
    PRIMARY KEY (email_id, address)
);

CREATE INDEX relay_incoming_address_idx ON app.relay_incoming (address);
CREATE INDEX relay_incoming_waiting_idx ON app.relay_incoming (next_try_at) WHERE done_at IS NULL;

CREATE TABLE app.relay_messages (
    id          uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    address     text        NOT NULL REFERENCES app.relay_addresses (address) ON DELETE CASCADE,
    message_id  uuid        UNIQUE REFERENCES app.messages (id) ON DELETE SET NULL,
    from_host   boolean     NOT NULL,
    text_key    bytea       NOT NULL CHECK (length(text_key) = 32),
    email_id    text,
    created_at  timestamptz NOT NULL DEFAULT now(),
    next_try_at timestamptz NOT NULL DEFAULT now(),
    sent_at     timestamptz,
    arrived_at  timestamptz,
    missed_at   timestamptz,
    UNIQUE (address, email_id)
);

CREATE INDEX relay_messages_waiting_idx ON app.relay_messages (next_try_at)
    WHERE NOT from_host AND arrived_at IS NULL AND missed_at IS NULL;

ALTER TABLE app.site_booking_messages
    ADD COLUMN from_host boolean,
    ADD COLUMN text_key  bytea CHECK (length(text_key) = 32),
    ADD COLUMN by_email  boolean NOT NULL DEFAULT false;

CREATE POLICY messages_migrator_update ON app.messages
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);
CREATE POLICY site_booking_messages_migrator_update ON app.site_booking_messages
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

ALTER TABLE app.relay_addresses ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.relay_addresses FORCE ROW LEVEL SECURITY;
CREATE POLICY relay_addresses_nobody ON app.relay_addresses
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY relay_addresses_migrator ON app.relay_addresses
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

ALTER TABLE app.relay_incoming ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.relay_incoming FORCE ROW LEVEL SECURITY;
CREATE POLICY relay_incoming_nobody ON app.relay_incoming
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY relay_incoming_migrator ON app.relay_incoming
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

ALTER TABLE app.relay_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.relay_messages FORCE ROW LEVEL SECURITY;
CREATE POLICY relay_messages_nobody ON app.relay_messages
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY relay_messages_migrator ON app.relay_messages
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

-- +goose StatementBegin
CREATE FUNCTION app.booking_of_relay_address(target text)
RETURNS uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT s.id
    FROM app.relay_addresses a
    JOIN app.site_bookings s ON s.guest_id = a.guest_id AND s.listing_id = a.listing_id
        AND s.starts_on = a.starts_on AND s.ends_on = a.ends_on
    WHERE a.address = target
    ORDER BY s.status IN ('booked', 'asked') DESC, s.opened_at DESC
    LIMIT 1
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.relay_address_of_booking(target uuid)
RETURNS text
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT a.address
    FROM app.site_bookings s
    JOIN app.relay_addresses a ON a.guest_id = s.guest_id AND a.listing_id = s.listing_id
        AND a.starts_on = s.starts_on AND a.ends_on = s.ends_on
    WHERE s.id = target
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.open_relay_address(target_listing uuid, stay_starts date, stay_ends date, new_address text)
RETURNS text
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.relay_addresses AS a (address, listing_id, host_id, guest_id, starts_on, ends_on)
    SELECT new_address, l.id, l.host_id, app.current_user_id(), stay_starts, stay_ends
    FROM app.listings l
    WHERE l.id = target_listing AND l.host_id <> app.current_user_id()
      AND NOT app.account_is_deleted(app.current_user_id())
    ON CONFLICT (guest_id, listing_id, starts_on, ends_on) DO UPDATE SET host_id = EXCLUDED.host_id
    RETURNING a.address
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.receive_relay_email(new_email_id text, recipients text[])
RETURNS bigint
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH saved AS (
        INSERT INTO app.relay_incoming (email_id, address)
        SELECT new_email_id, a.address FROM app.relay_addresses a WHERE a.address = ANY (recipients)
        ON CONFLICT DO NOTHING
        RETURNING 1
    )
    SELECT count(*) FROM saved
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.claim_relay_incoming()
RETURNS TABLE (claimed_email text, claimed_address text, claimed_guest uuid, tried integer)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_incoming i
    SET attempts = i.attempts + 1,
        next_try_at = clock_timestamp() + least(interval '1 minute' * power(2, i.attempts), interval '3 hours')
    FROM app.relay_addresses a
    WHERE a.address = i.address AND (i.email_id, i.address) = (
        SELECT due.email_id, due.address FROM app.relay_incoming due
        WHERE due.done_at IS NULL AND due.next_try_at <= clock_timestamp()
        ORDER BY due.next_try_at
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING i.email_id, i.address, a.guest_id, i.attempts
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.finish_relay_incoming(target_email text, target_address text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_incoming i SET done_at = clock_timestamp()
    WHERE i.email_id = target_email AND i.address = target_address
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.hear_from_hospitable(target text, new_reply_to text, new_subject text, new_message_id text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_addresses a
    SET reply_to = coalesce(new_reply_to, a.reply_to),
        reply_subject = CASE WHEN new_reply_to IS NULL THEN a.reply_subject ELSE left(new_subject, 500) END,
        reply_message_id = CASE WHEN new_reply_to IS NULL THEN a.reply_message_id ELSE left(new_message_id, 1000) END
    WHERE a.address = target;
    UPDATE app.site_bookings s SET look_at = clock_timestamp()
    WHERE s.id = app.booking_of_relay_address(target) AND s.status = 'opened' AND s.look_at IS NULL;
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.post_relay_message(
    target text, source_email text, said_by_host boolean, body_key bytea, message_body text,
    new_message_id uuid, new_conversation_id uuid
)
RETURNS TABLE (thread uuid, guest uuid, host uuid, posted_at timestamptz)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    place uuid;
    copied bytea;
    booking uuid := app.booking_of_relay_address(target);
BEGIN
    SELECT a.listing_id, a.guest_id, a.host_id INTO place, guest, host
    FROM app.relay_addresses a
    WHERE a.address = target
    FOR UPDATE;

    IF NOT FOUND OR guest = host
       OR EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id IN (guest, host))
       OR EXISTS (SELECT 1 FROM app.relay_messages r WHERE r.address = target AND r.email_id = source_email)
    THEN
        RETURN;
    END IF;

    IF said_by_host THEN
        UPDATE app.site_booking_messages b
        SET by_email = true
        WHERE b.site_booking_id = booking AND b.fingerprint = (
            SELECT same.fingerprint FROM app.site_booking_messages same
            WHERE same.site_booking_id = booking AND same.from_host
              AND same.text_key = body_key AND NOT same.by_email
            ORDER BY same.created_at
            LIMIT 1
        )
        RETURNING b.fingerprint INTO copied;
        IF copied IS NOT NULL THEN
            INSERT INTO app.relay_messages (address, from_host, text_key, email_id, arrived_at)
            VALUES (target, true, body_key, source_email, clock_timestamp());
            RETURN;
        END IF;
    END IF;

    INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
    VALUES (new_conversation_id, place, guest, host, clock_timestamp())
    ON CONFLICT (listing_id, guest_id) DO NOTHING;

    SELECT c.id, c.host_id INTO thread, host
    FROM app.conversations c
    WHERE c.listing_id = place AND c.guest_id = guest
    FOR UPDATE;
    posted_at := clock_timestamp();

    INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at)
    VALUES (new_message_id, thread, CASE WHEN said_by_host THEN host ELSE guest END, message_body, posted_at);
    INSERT INTO app.relay_messages (address, message_id, from_host, text_key, email_id)
    VALUES (target, new_message_id, said_by_host, body_key, source_email);

    UPDATE app.conversations c
    SET last_message_at = posted_at, last_message_preview = left(message_body, 200)
    WHERE c.id = thread;

    RETURN NEXT;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.queue_relay_message(target uuid, body_key bytea)
RETURNS boolean
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH queued AS (
        INSERT INTO app.relay_messages (address, message_id, from_host, text_key)
        SELECT a.address, m.id, false, body_key
        FROM app.messages m
        JOIN app.conversations c ON c.id = m.conversation_id
        JOIN app.relay_addresses a ON a.guest_id = c.guest_id AND a.listing_id = c.listing_id
        LEFT JOIN app.site_bookings s ON s.id = app.booking_of_relay_address(a.address)
        WHERE m.id = target AND m.sender_id = app.current_user_id() AND c.guest_id = m.sender_id
          AND m.body <> '' AND m.image_key IS NULL AND m.sticker IS NULL
          AND a.reply_to IS NOT NULL
        ORDER BY s.status IS NOT DISTINCT FROM 'cancelled',
                 coalesce(s.stay_ends, a.ends_on) < current_date,
                 abs(coalesce(s.stay_starts, a.starts_on) - current_date)
        LIMIT 1
        ON CONFLICT DO NOTHING
        RETURNING 1
    )
    SELECT EXISTS (SELECT 1 FROM queued)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.claim_relay_outgoing()
RETURNS TABLE (
    claimed_id uuid, claimed_message uuid, message_body text, claimed_address text, claimed_reply_to text,
    claimed_subject text, claimed_reply_message_id text, claimed_guest uuid, claimed_host uuid, claimed_reservation text
)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_messages r
    SET next_try_at = clock_timestamp() + interval '1 minute'
    FROM app.relay_addresses a, app.messages m
    WHERE a.address = r.address AND m.id = r.message_id AND r.id = (
        SELECT due.id FROM app.relay_messages due
        WHERE NOT due.from_host AND due.message_id IS NOT NULL AND due.sent_at IS NULL
          AND due.arrived_at IS NULL AND due.missed_at IS NULL
          AND due.next_try_at <= clock_timestamp()
        ORDER BY due.created_at
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING r.id, m.id, m.body, a.address, a.reply_to, a.reply_subject, a.reply_message_id, a.guest_id, a.host_id,
        (SELECT s.hospitable_reservation_id FROM app.site_bookings s WHERE s.id = app.booking_of_relay_address(a.address))
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_relay_sent(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_messages r SET sent_at = clock_timestamp() WHERE r.id = target;
    UPDATE app.site_bookings s
    SET messages_look_at = least(s.messages_look_at, clock_timestamp() + interval '45 seconds')
    WHERE s.status = 'booked' AND s.id = (
        SELECT app.booking_of_relay_address(r.address) FROM app.relay_messages r WHERE r.id = target
    );
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_relay_missed(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_messages r SET missed_at = clock_timestamp()
    WHERE r.id = target AND r.arrived_at IS NULL
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.note_booking_email(target uuid, used_email text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_addresses a
    SET changed_at = CASE
        WHEN lower(btrim(used_email)) = a.address THEN NULL
        ELSE coalesce(a.changed_at, clock_timestamp())
    END
    WHERE a.address = app.relay_address_of_booking(target) AND btrim(used_email) <> ''
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.note_relay_email(target text, used_email text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.relay_addresses a
    SET changed_at = CASE
        WHEN lower(btrim(used_email)) = a.address THEN NULL
        ELSE coalesce(a.changed_at, clock_timestamp())
    END
    WHERE a.address = target AND btrim(used_email) <> ''
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.give_up_on_relay_messages()
RETURNS bigint
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH missed AS (
        UPDATE app.relay_messages r SET missed_at = clock_timestamp()
        WHERE NOT r.from_host AND r.arrived_at IS NULL AND r.missed_at IS NULL
          AND r.created_at <= clock_timestamp() - interval '12 minutes'
        RETURNING 1
    )
    SELECT count(*) FROM missed
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.forget_old_relay_mail()
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    DELETE FROM app.relay_incoming i WHERE i.received_at < now() - interval '7 days';
    DELETE FROM app.relay_addresses a
    WHERE a.ends_on < current_date - 60
      AND coalesce(
          (SELECT max(s.stay_ends) FROM app.site_bookings s
           WHERE s.guest_id = a.guest_id AND s.listing_id = a.listing_id
             AND s.starts_on = a.starts_on AND s.ends_on = a.ends_on),
          a.ends_on
      ) < current_date - 60;
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.booking_email_changed(target_conversation uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1
        FROM app.conversations c
        JOIN app.relay_addresses a ON a.guest_id = c.guest_id AND a.listing_id = c.listing_id
        JOIN app.site_bookings s ON s.id = app.booking_of_relay_address(a.address)
        WHERE c.id = target_conversation AND c.guest_id = app.current_user_id()
          AND a.changed_at IS NOT NULL AND s.status = 'booked'
          AND coalesce(s.stay_ends, a.ends_on) >= current_date
    )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.erase_relay_of_deleted_account()
RETURNS trigger
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    DELETE FROM app.relay_addresses a WHERE a.guest_id = NEW.account_id;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

CREATE TRIGGER account_deletions_erase_relay
    AFTER INSERT ON app.account_deletions
    FOR EACH ROW EXECUTE FUNCTION app.erase_relay_of_deleted_account();

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.claim_site_booking_messages()
RETURNS TABLE (claimed_id uuid, claimed_host uuid, claimed_reservation text)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET messages_look_at = clock_timestamp() + CASE
        WHEN EXISTS (
            SELECT 1 FROM app.relay_messages r
            WHERE r.address = app.relay_address_of_booking(s.id) AND NOT r.from_host
              AND r.sent_at IS NOT NULL AND r.arrived_at IS NULL AND r.missed_at IS NULL
        ) THEN interval '2 minutes'
        WHEN coalesce(s.stay_starts, s.starts_on) <= current_date + 2 THEN interval '5 minutes'
        ELSE interval '15 minutes'
    END
    WHERE s.id = (
        SELECT due.id
        FROM app.site_bookings due
        WHERE due.status = 'booked'
          AND due.hospitable_reservation_id IS NOT NULL
          AND (due.messages_look_at IS NULL OR due.messages_look_at <= clock_timestamp())
          AND coalesce(due.stay_ends, due.ends_on) >= current_date - 7
        ORDER BY due.messages_look_at NULLS FIRST
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.host_id, s.hospitable_reservation_id
$$;
-- +goose StatementEnd

DROP FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid);

-- +goose StatementBegin
CREATE FUNCTION app.post_site_booking_message(
    target uuid, seen bytea, from_host boolean, by_a_rule boolean, message_body text,
    new_message_id uuid, new_conversation_id uuid, body_key bytea
)
RETURNS TABLE (thread uuid, guest uuid, host uuid, posted_at timestamptz)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    place uuid;
    already uuid;
BEGIN
    SELECT s.listing_id, s.guest_id, s.host_id INTO place, guest, host
    FROM app.site_bookings s
    WHERE s.id = target AND s.status = 'booked'
    FOR SHARE;

    IF NOT FOUND OR guest = host
       OR EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id IN (guest, host))
    THEN
        RETURN;
    END IF;

    INSERT INTO app.site_booking_messages (site_booking_id, fingerprint, from_host, text_key)
    VALUES (target, seen, post_site_booking_message.from_host, body_key)
    ON CONFLICT DO NOTHING;
    IF NOT FOUND THEN
        RETURN;
    END IF;

    PERFORM 1 FROM app.relay_addresses a WHERE a.address = app.relay_address_of_booking(target) FOR UPDATE;
    UPDATE app.relay_messages r
    SET arrived_at = clock_timestamp()
    WHERE r.id = (
        SELECT same.id FROM app.relay_messages same
        WHERE same.address = app.relay_address_of_booking(target)
          AND same.from_host = post_site_booking_message.from_host
          AND same.text_key = body_key
          AND same.arrived_at IS NULL
          AND (same.from_host OR same.sent_at IS NOT NULL)
        ORDER BY same.created_at
        LIMIT 1
    )
    RETURNING r.id INTO already;
    IF already IS NOT NULL THEN
        UPDATE app.messages m SET automatic = true
        FROM app.relay_messages r
        WHERE r.id = already AND m.id = r.message_id AND by_a_rule;
        UPDATE app.site_booking_messages b SET by_email = true
        WHERE b.site_booking_id = target AND b.fingerprint = seen;
        RETURN;
    END IF;

    INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
    VALUES (new_conversation_id, place, guest, host, clock_timestamp())
    ON CONFLICT (listing_id, guest_id) DO NOTHING;

    SELECT c.id, c.host_id INTO thread, host
    FROM app.conversations c
    WHERE c.listing_id = place AND c.guest_id = guest
    FOR UPDATE;
    posted_at := clock_timestamp();

    INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic)
    VALUES (new_message_id, thread, CASE WHEN from_host THEN host ELSE guest END, message_body, posted_at, by_a_rule);

    UPDATE app.conversations c
    SET last_message_at = posted_at, last_message_preview = left(message_body, 200)
    WHERE c.id = thread;

    RETURN NEXT;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.member_emails_awaiting(batch_size integer, include_categorized boolean)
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
        AND NOT EXISTS (
            SELECT 1 FROM app.relay_messages r
            WHERE r.message_id = m.id
              AND (r.from_host OR r.arrived_at IS NOT NULL
                   OR (r.missed_at IS NULL AND r.created_at > now() - interval '12 minutes'))
        )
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
                         'payout_sent', 'payout_setup_needed', 'payout_on_hold', 'cashback_paid', 'cashback_earned', 'site_booking_question')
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

REVOKE ALL ON FUNCTION app.booking_of_relay_address(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.relay_address_of_booking(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.open_relay_address(uuid, date, date, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.receive_relay_email(text, text[]) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.claim_relay_incoming() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.finish_relay_incoming(text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.hear_from_hospitable(text, text, text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.post_relay_message(text, text, boolean, bytea, text, uuid, uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.queue_relay_message(uuid, bytea) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.claim_relay_outgoing() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_relay_sent(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_relay_missed(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.note_booking_email(uuid, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.note_relay_email(text, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.give_up_on_relay_messages() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.forget_old_relay_mail() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.booking_email_changed(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.erase_relay_of_deleted_account() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid, bytea) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_relay_address(uuid, date, date, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.receive_relay_email(text, text[]) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.claim_relay_incoming() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.finish_relay_incoming(text, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.hear_from_hospitable(text, text, text, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.post_relay_message(text, text, boolean, bytea, text, uuid, uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.queue_relay_message(uuid, bytea) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.claim_relay_outgoing() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_relay_sent(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_relay_missed(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.note_booking_email(uuid, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.note_relay_email(text, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.give_up_on_relay_messages() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.forget_old_relay_mail() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.booking_email_changed(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid, bytea) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.member_emails_awaiting(batch_size integer, include_categorized boolean)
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
                         'payout_sent', 'payout_setup_needed', 'payout_on_hold', 'cashback_paid', 'cashback_earned', 'site_booking_question')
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

DROP FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid, bytea);

-- +goose StatementBegin
CREATE FUNCTION app.post_site_booking_message(
    target uuid, seen bytea, from_host boolean, by_a_rule boolean, message_body text,
    new_message_id uuid, new_conversation_id uuid
)
RETURNS TABLE (thread uuid, guest uuid, host uuid, posted_at timestamptz)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    place uuid;
BEGIN
    SELECT s.listing_id, s.guest_id, s.host_id INTO place, guest, host
    FROM app.site_bookings s
    WHERE s.id = target AND s.status = 'booked'
    FOR SHARE;

    IF NOT FOUND OR guest = host
       OR EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id IN (guest, host))
    THEN
        RETURN;
    END IF;

    INSERT INTO app.site_booking_messages (site_booking_id, fingerprint)
    VALUES (target, seen)
    ON CONFLICT DO NOTHING;
    IF NOT FOUND THEN
        RETURN;
    END IF;

    INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
    VALUES (new_conversation_id, place, guest, host, clock_timestamp())
    ON CONFLICT (listing_id, guest_id) DO NOTHING;

    SELECT c.id, c.host_id INTO thread, host
    FROM app.conversations c
    WHERE c.listing_id = place AND c.guest_id = guest
    FOR UPDATE;
    posted_at := clock_timestamp();

    INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic)
    VALUES (new_message_id, thread, CASE WHEN from_host THEN host ELSE guest END, message_body, posted_at, by_a_rule);

    UPDATE app.conversations c
    SET last_message_at = posted_at, last_message_preview = left(message_body, 200)
    WHERE c.id = thread;

    RETURN NEXT;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.claim_site_booking_messages()
RETURNS TABLE (claimed_id uuid, claimed_host uuid, claimed_reservation text)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET messages_look_at = clock_timestamp() + CASE
        WHEN coalesce(s.stay_starts, s.starts_on) <= current_date + 2 THEN interval '5 minutes'
        ELSE interval '15 minutes'
    END
    WHERE s.id = (
        SELECT due.id
        FROM app.site_bookings due
        WHERE due.status = 'booked'
          AND due.hospitable_reservation_id IS NOT NULL
          AND (due.messages_look_at IS NULL OR due.messages_look_at <= clock_timestamp())
          AND coalesce(due.stay_ends, due.ends_on) >= current_date - 7
        ORDER BY due.messages_look_at NULLS FIRST
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.host_id, s.hospitable_reservation_id
$$;
-- +goose StatementEnd

DROP TRIGGER account_deletions_erase_relay ON app.account_deletions;
DROP FUNCTION app.erase_relay_of_deleted_account();
DROP FUNCTION app.booking_email_changed(uuid);
DROP FUNCTION app.forget_old_relay_mail();
DROP FUNCTION app.give_up_on_relay_messages();
DROP FUNCTION app.note_relay_email(text, text);
DROP FUNCTION app.note_booking_email(uuid, text);
DROP FUNCTION app.mark_relay_missed(uuid);
DROP FUNCTION app.mark_relay_sent(uuid);
DROP FUNCTION app.claim_relay_outgoing();
DROP FUNCTION app.queue_relay_message(uuid, bytea);
DROP FUNCTION app.post_relay_message(text, text, boolean, bytea, text, uuid, uuid);
DROP FUNCTION app.hear_from_hospitable(text, text, text, text);
DROP FUNCTION app.finish_relay_incoming(text, text);
DROP FUNCTION app.claim_relay_incoming();
DROP FUNCTION app.receive_relay_email(text, text[]);
DROP FUNCTION app.open_relay_address(uuid, date, date, text);
DROP FUNCTION app.relay_address_of_booking(uuid);
DROP FUNCTION app.booking_of_relay_address(text);
DROP POLICY messages_migrator_update ON app.messages;
DROP POLICY site_booking_messages_migrator_update ON app.site_booking_messages;
ALTER TABLE app.site_booking_messages DROP COLUMN by_email, DROP COLUMN text_key, DROP COLUMN from_host;
DROP TABLE app.relay_messages;
DROP TABLE app.relay_incoming;
DROP TABLE app.relay_addresses;
