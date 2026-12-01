-- +goose Up

ALTER TABLE app.listing_auto_messages ALTER COLUMN listing_id DROP NOT NULL;

CREATE INDEX listing_auto_messages_host_wide_idx ON app.listing_auto_messages (host_id, created_at, id)
    WHERE listing_id IS NULL;

DROP POLICY listing_auto_messages_insert ON app.listing_auto_messages;
DROP POLICY listing_auto_messages_update ON app.listing_auto_messages;

CREATE POLICY listing_auto_messages_insert ON app.listing_auto_messages
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        host_id = app.current_user_id()
        AND (
            listing_id IS NULL
            OR EXISTS (
                SELECT 1 FROM app.listings l
                WHERE l.id = listing_auto_messages.listing_id AND l.host_id = app.current_user_id()
            )
        )
    );

CREATE POLICY listing_auto_messages_update ON app.listing_auto_messages
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id())
    WITH CHECK (
        host_id = app.current_user_id()
        AND (
            listing_id IS NULL
            OR EXISTS (
                SELECT 1 FROM app.listings l
                WHERE l.id = listing_auto_messages.listing_id AND l.host_id = app.current_user_id()
            )
        )
    );

DROP FUNCTION app.auto_message_candidates(uuid, uuid, integer);

-- +goose StatementBegin
CREATE FUNCTION app.auto_message_candidates(after_booking_id uuid, after_auto_message_id uuid, batch_size integer)
RETURNS TABLE (
    booking_id uuid,
    auto_message_id uuid,
    trigger text,
    body text,
    private boolean,
    quotes_secret boolean,
    has_arrival_guide boolean,
    has_entry_code boolean,
    active_since timestamptz,
    updated_at timestamptz,
    confirmed_at timestamptz,
    starts_on date,
    ends_on date,
    check_in_time text,
    check_out_time text,
    time_zone text,
    guest_name text,
    listing_title text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, t.id, t.trigger, t.body, t.private,
           coalesce(length(a.entry_code) >= 3 AND position(lower(a.entry_code) IN lower(t.body)) > 0, false)
               OR coalesce(length(a.wifi_password) >= 3 AND position(lower(a.wifi_password) IN lower(t.body)) > 0, false),
           a.listing_id IS NOT NULL,
           coalesce(length(btrim(a.entry_code)) > 0, false),
           t.active_since, t.updated_at,
           coalesce(p.last_event_at, p.updated_at),
           b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
           coalesce(n.display_name, ''), l.title
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    JOIN app.payments p ON p.booking_id = b.id AND p.status = 'succeeded'
    JOIN app.listing_auto_messages t ON t.host_id = l.host_id AND t.enabled
        AND (
            t.listing_id = l.id
            OR (
                t.listing_id IS NULL
                AND NOT EXISTS (
                    SELECT 1 FROM app.listing_auto_messages own
                    WHERE own.listing_id = l.id AND own.host_id = l.host_id AND own.trigger = t.trigger
                )
            )
        )
    LEFT JOIN app.listing_arrival_guides a ON a.listing_id = l.id
    LEFT JOIN app.booking_stays s ON s.booking_id = b.id
    LEFT JOIN app.account_names n ON n.account_id = b.guest_id
    WHERE (b.id, t.id) > (after_booking_id, after_auto_message_id)
      AND b.status = 'confirmed'
      AND b.guest_id <> l.host_id
      AND b.ends_on >= current_date - 1
      AND (t.trigger = 'booking_confirmed' OR b.starts_on <= current_date + 4)
      AND s.checked_out_at IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM app.booking_auto_messages d
          WHERE d.booking_id = b.id AND d.auto_message_id = t.id
      )
    ORDER BY b.id, t.id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.auto_message_candidates(uuid, uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.auto_message_candidates(uuid, uuid, integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.post_auto_message(
    target_booking_id uuid,
    target_auto_message_id uuid,
    expected_updated_at timestamptz,
    new_message_id uuid,
    new_conversation_id uuid,
    visible_body text,
    private_body text
)
RETURNS TABLE (conversation_id uuid, guest_id uuid, host_id uuid, created_at timestamptz)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
DECLARE
    target_listing uuid;
    target_guest uuid;
    target_host uuid;
    thread uuid;
    posted_at timestamptz := clock_timestamp();
BEGIN
    SELECT b.listing_id, b.guest_id INTO target_listing, target_guest
    FROM app.bookings b
    WHERE b.id = target_booking_id AND b.status = 'confirmed'
    FOR SHARE;

    SELECT l.host_id INTO target_host
    FROM app.listings l
    JOIN app.listing_auto_messages t ON t.host_id = l.host_id
        AND (
            t.listing_id = l.id
            OR (
                t.listing_id IS NULL
                AND NOT EXISTS (
                    SELECT 1 FROM app.listing_auto_messages own
                    WHERE own.listing_id = l.id AND own.host_id = l.host_id AND own.trigger = t.trigger
                )
            )
        )
    WHERE l.id = target_listing
      AND t.id = target_auto_message_id
      AND t.enabled
      AND t.updated_at = expected_updated_at;

    IF target_host IS NULL OR target_guest = target_host THEN
        RETURN;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM app.payments p WHERE p.booking_id = target_booking_id AND p.status = 'succeeded')
       OR EXISTS (SELECT 1 FROM app.booking_stays s WHERE s.booking_id = target_booking_id AND s.checked_out_at IS NOT NULL)
    THEN
        RETURN;
    END IF;

    INSERT INTO app.booking_auto_messages (booking_id, auto_message_id)
    VALUES (target_booking_id, target_auto_message_id)
    ON CONFLICT (booking_id, auto_message_id) DO NOTHING;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
    VALUES (new_conversation_id, target_listing, target_guest, target_host, posted_at)
    ON CONFLICT (listing_id, guest_id) DO NOTHING;

    SELECT c.id INTO thread
    FROM app.conversations c
    WHERE c.listing_id = target_listing AND c.guest_id = target_guest;

    INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic, private)
    VALUES (new_message_id, thread, target_host, visible_body, posted_at, true, private_body IS NOT NULL);

    IF private_body IS NOT NULL THEN
        INSERT INTO app.message_private_bodies (message_id, booking_id, body)
        VALUES (new_message_id, target_booking_id, private_body);
    END IF;

    UPDATE app.booking_auto_messages d
    SET message_id = new_message_id
    WHERE d.booking_id = target_booking_id AND d.auto_message_id = target_auto_message_id;

    UPDATE app.conversations c
    SET last_message_at = posted_at, last_message_preview = left(visible_body, 200)
    WHERE c.id = thread;

    RETURN QUERY SELECT thread, target_guest, target_host, posted_at;
END
$$;
-- +goose StatementEnd

-- +goose Down

ALTER TABLE app.listing_auto_messages NO FORCE ROW LEVEL SECURITY;
DELETE FROM app.listing_auto_messages WHERE listing_id IS NULL;
ALTER TABLE app.listing_auto_messages FORCE ROW LEVEL SECURITY;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.post_auto_message(
    target_booking_id uuid,
    target_auto_message_id uuid,
    expected_updated_at timestamptz,
    new_message_id uuid,
    new_conversation_id uuid,
    visible_body text,
    private_body text
)
RETURNS TABLE (conversation_id uuid, guest_id uuid, host_id uuid, created_at timestamptz)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
DECLARE
    target_listing uuid;
    target_guest uuid;
    target_host uuid;
    thread uuid;
    posted_at timestamptz := clock_timestamp();
BEGIN
    SELECT b.listing_id, b.guest_id INTO target_listing, target_guest
    FROM app.bookings b
    WHERE b.id = target_booking_id AND b.status = 'confirmed'
    FOR SHARE;

    SELECT l.host_id INTO target_host
    FROM app.listings l
    JOIN app.listing_auto_messages t ON t.listing_id = l.id AND t.host_id = l.host_id
    WHERE l.id = target_listing
      AND t.id = target_auto_message_id
      AND t.enabled
      AND t.updated_at = expected_updated_at;

    IF target_host IS NULL OR target_guest = target_host THEN
        RETURN;
    END IF;

    IF NOT EXISTS (SELECT 1 FROM app.payments p WHERE p.booking_id = target_booking_id AND p.status = 'succeeded')
       OR EXISTS (SELECT 1 FROM app.booking_stays s WHERE s.booking_id = target_booking_id AND s.checked_out_at IS NOT NULL)
    THEN
        RETURN;
    END IF;

    INSERT INTO app.booking_auto_messages (booking_id, auto_message_id)
    VALUES (target_booking_id, target_auto_message_id)
    ON CONFLICT (booking_id, auto_message_id) DO NOTHING;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
    VALUES (new_conversation_id, target_listing, target_guest, target_host, posted_at)
    ON CONFLICT (listing_id, guest_id) DO NOTHING;

    SELECT c.id INTO thread
    FROM app.conversations c
    WHERE c.listing_id = target_listing AND c.guest_id = target_guest;

    INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, automatic, private)
    VALUES (new_message_id, thread, target_host, visible_body, posted_at, true, private_body IS NOT NULL);

    IF private_body IS NOT NULL THEN
        INSERT INTO app.message_private_bodies (message_id, booking_id, body)
        VALUES (new_message_id, target_booking_id, private_body);
    END IF;

    UPDATE app.booking_auto_messages d
    SET message_id = new_message_id
    WHERE d.booking_id = target_booking_id AND d.auto_message_id = target_auto_message_id;

    UPDATE app.conversations c
    SET last_message_at = posted_at, last_message_preview = left(visible_body, 200)
    WHERE c.id = thread;

    RETURN QUERY SELECT thread, target_guest, target_host, posted_at;
END
$$;
-- +goose StatementEnd

DROP FUNCTION app.auto_message_candidates(uuid, uuid, integer);

-- +goose StatementBegin
CREATE FUNCTION app.auto_message_candidates(after_booking_id uuid, after_auto_message_id uuid, batch_size integer)
RETURNS TABLE (
    booking_id uuid,
    auto_message_id uuid,
    trigger text,
    body text,
    private boolean,
    quotes_secret boolean,
    has_arrival_guide boolean,
    active_since timestamptz,
    updated_at timestamptz,
    confirmed_at timestamptz,
    starts_on date,
    ends_on date,
    check_in_time text,
    check_out_time text,
    time_zone text,
    guest_name text,
    listing_title text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, t.id, t.trigger, t.body, t.private,
           coalesce(length(a.entry_code) >= 3 AND position(lower(a.entry_code) IN lower(t.body)) > 0, false)
               OR coalesce(length(a.wifi_password) >= 3 AND position(lower(a.wifi_password) IN lower(t.body)) > 0, false),
           a.listing_id IS NOT NULL, t.active_since, t.updated_at,
           coalesce(p.last_event_at, p.updated_at),
           b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
           coalesce(n.display_name, ''), l.title
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    JOIN app.payments p ON p.booking_id = b.id AND p.status = 'succeeded'
    JOIN app.listing_auto_messages t ON t.listing_id = l.id AND t.host_id = l.host_id AND t.enabled
    LEFT JOIN app.listing_arrival_guides a ON a.listing_id = l.id
    LEFT JOIN app.booking_stays s ON s.booking_id = b.id
    LEFT JOIN app.account_names n ON n.account_id = b.guest_id
    WHERE (b.id, t.id) > (after_booking_id, after_auto_message_id)
      AND b.status = 'confirmed'
      AND b.guest_id <> l.host_id
      AND b.ends_on >= current_date - 1
      AND (t.trigger = 'booking_confirmed' OR b.starts_on <= current_date + 4)
      AND s.checked_out_at IS NULL
      AND NOT EXISTS (
          SELECT 1 FROM app.booking_auto_messages d
          WHERE d.booking_id = b.id AND d.auto_message_id = t.id
      )
    ORDER BY b.id, t.id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.auto_message_candidates(uuid, uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.auto_message_candidates(uuid, uuid, integer) TO __APP_ROLE__;

DROP POLICY listing_auto_messages_update ON app.listing_auto_messages;
DROP POLICY listing_auto_messages_insert ON app.listing_auto_messages;

CREATE POLICY listing_auto_messages_insert ON app.listing_auto_messages
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_auto_messages.listing_id AND l.host_id = app.current_user_id()
        )
    );

CREATE POLICY listing_auto_messages_update ON app.listing_auto_messages
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id())
    WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_auto_messages.listing_id AND l.host_id = app.current_user_id()
        )
    );

DROP INDEX app.listing_auto_messages_host_wide_idx;

ALTER TABLE app.listing_auto_messages ALTER COLUMN listing_id SET NOT NULL;
