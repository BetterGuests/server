-- +goose Up

ALTER TABLE app.site_bookings ADD COLUMN messages_look_at timestamptz;

CREATE INDEX site_bookings_messages_idx
    ON app.site_bookings (messages_look_at NULLS FIRST)
    WHERE status = 'booked' AND hospitable_reservation_id IS NOT NULL;

CREATE TABLE app.site_booking_messages (
    site_booking_id uuid        NOT NULL REFERENCES app.site_bookings (id) ON DELETE CASCADE,
    fingerprint     bytea       NOT NULL CHECK (length(fingerprint) = 32),
    created_at      timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_booking_id, fingerprint)
);

ALTER TABLE app.site_booking_messages ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.site_booking_messages FORCE ROW LEVEL SECURITY;

CREATE POLICY site_booking_messages_nobody ON app.site_booking_messages
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY site_booking_messages_migrator_select ON app.site_booking_messages
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY site_booking_messages_migrator_insert ON app.site_booking_messages
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);

DROP POLICY messages_migrator_insert_automatic ON app.messages;
CREATE POLICY messages_migrator_insert_from_a_person ON app.messages
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (sender_id IS NOT NULL);

-- +goose StatementBegin
CREATE FUNCTION app.claim_site_booking_messages()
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

-- +goose StatementBegin
CREATE FUNCTION app.pause_site_booking_messages(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET messages_look_at = clock_timestamp() + interval '1 day'
    WHERE s.id = target
$$;
-- +goose StatementEnd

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

REVOKE ALL ON FUNCTION app.claim_site_booking_messages() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.pause_site_booking_messages(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking_messages() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.pause_site_booking_messages(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.post_site_booking_message(uuid, bytea, boolean, boolean, text, uuid, uuid);
DROP FUNCTION app.pause_site_booking_messages(uuid);
DROP FUNCTION app.claim_site_booking_messages();
DROP POLICY messages_migrator_insert_from_a_person ON app.messages;
CREATE POLICY messages_migrator_insert_automatic ON app.messages
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (automatic AND sender_id IS NOT NULL);
DROP TABLE app.site_booking_messages;
DROP INDEX app.site_bookings_messages_idx;
ALTER TABLE app.site_bookings DROP COLUMN messages_look_at;
