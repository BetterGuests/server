-- +goose Up

CREATE TABLE app.repull_places (
    listing_id    uuid        PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    host_id       uuid        NOT NULL REFERENCES app.accounts (id),
    place_id      bigint      NOT NULL UNIQUE CHECK (place_id > 0),
    connected     boolean     NOT NULL,
    lease         uuid,
    leased_until  timestamptz,
    last_error    text        CHECK (length(last_error) <= 500),
    checked_at    timestamptz,
    synced_at     timestamptz,
    sync_asked_at timestamptz,
    inactive_at   timestamptz,
    linked_at     timestamptz NOT NULL DEFAULT now(),
    UNIQUE (listing_id, place_id),
    CHECK ((lease IS NULL) = (leased_until IS NULL))
);

CREATE INDEX repull_places_host_idx ON app.repull_places (host_id);
CREATE INDEX repull_places_check_idx ON app.repull_places (checked_at NULLS FIRST);

CREATE TABLE app.repull_sends (
    booking_id        uuid        PRIMARY KEY REFERENCES app.bookings (id),
    place_id          bigint      NOT NULL CHECK (place_id > 0),
    state             text        NOT NULL DEFAULT 'sending'
        CHECK (state IN ('sending', 'sent', 'refused', 'cancelled', 'dropped')),
    send_key          text        NOT NULL UNIQUE CHECK (length(send_key) BETWEEN 1 AND 255),
    key_number        integer     NOT NULL DEFAULT 1,
    key_made_at       timestamptz NOT NULL DEFAULT clock_timestamp(),
    wanted_at         timestamptz NOT NULL DEFAULT clock_timestamp(),
    asked_at          timestamptz,
    surely_made       boolean     NOT NULL DEFAULT false,
    reservation_id    bigint      UNIQUE CHECK (reservation_id > 0),
    past_reservations bigint[]    NOT NULL DEFAULT '{}',
    lease             uuid,
    leased_until      timestamptz,
    failures          integer     NOT NULL DEFAULT 0,
    retry_at          timestamptz NOT NULL DEFAULT now(),
    last_error        text        CHECK (length(last_error) <= 500),
    cancel_due_at     timestamptz,
    sent_at           timestamptz,
    refused_at        timestamptz,
    cancelled_at      timestamptz,
    dropped_at        timestamptz,
    created_at        timestamptz NOT NULL DEFAULT now(),
    CHECK ((lease IS NULL) = (leased_until IS NULL)),
    CHECK ((state IN ('sent', 'cancelled')) = (reservation_id IS NOT NULL)),
    CHECK ((state IN ('sent', 'cancelled')) = (sent_at IS NOT NULL)),
    CHECK ((state = 'refused') = (refused_at IS NOT NULL)),
    CHECK ((state = 'cancelled') = (cancelled_at IS NOT NULL)),
    CHECK ((state = 'dropped') = (dropped_at IS NOT NULL)),
    CHECK (NOT surely_made OR asked_at IS NOT NULL)
);

CREATE INDEX repull_sends_open_idx ON app.repull_sends (retry_at) WHERE state IN ('sending', 'sent');
CREATE INDEX repull_sends_place_idx ON app.repull_sends (place_id) WHERE state IN ('sending', 'sent');

CREATE TABLE app.repull_events (
    event_id    text        PRIMARY KEY CHECK (length(event_id) BETWEEN 1 AND 255),
    event_type  text        NOT NULL CHECK (length(event_type) <= 255),
    place_id    bigint,
    received_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE app.repull_places ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.repull_places FORCE ROW LEVEL SECURITY;
ALTER TABLE app.repull_sends ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.repull_sends FORCE ROW LEVEL SECURITY;
ALTER TABLE app.repull_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.repull_events FORCE ROW LEVEL SECURITY;

CREATE POLICY repull_places_select ON app.repull_places
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY repull_places_migrator_select ON app.repull_places
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY repull_places_migrator_insert ON app.repull_places
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY repull_places_migrator_update ON app.repull_places
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY repull_sends_nobody ON app.repull_sends
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY repull_sends_migrator_select ON app.repull_sends
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY repull_sends_migrator_insert ON app.repull_sends
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY repull_sends_migrator_update ON app.repull_sends
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY repull_events_nobody ON app.repull_events
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY repull_events_migrator_select ON app.repull_events
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY repull_events_migrator_insert ON app.repull_events
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);

GRANT SELECT ON app.repull_places TO __APP_ROLE__;

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_cancelled_by_check,
    ADD CONSTRAINT booking_cancellations_cancelled_by_check
        CHECK (cancelled_by IN ('guest', 'host', 'expired', 'team', 'payment_failed', 'dates_taken'));

CREATE POLICY booking_cancellations_dates_taken ON app.booking_cancellations
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (cancelled_by = 'dates_taken' AND amount_cents = 0);
CREATE POLICY bookings_dates_taken ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (status = 'requested')
    WITH CHECK (
        status = 'cancelled'
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'dates_taken'
        )
    );

ALTER TABLE app.listing_calendar_blocks
    ADD COLUMN repull_place_id bigint,
    ADD CONSTRAINT listing_calendar_blocks_repull_place_fkey
        FOREIGN KEY (listing_id, repull_place_id)
        REFERENCES app.repull_places (listing_id, place_id) ON DELETE CASCADE,
    DROP CONSTRAINT listing_calendar_blocks_one_source,
    ADD CONSTRAINT listing_calendar_blocks_one_source
        CHECK (num_nonnulls(feed_id, channel_booking_id, repull_place_id) <= 1);

CREATE INDEX listing_calendar_blocks_repull_idx
    ON app.listing_calendar_blocks (listing_id, repull_place_id);

CREATE POLICY listing_calendar_blocks_repull_insert ON app.listing_calendar_blocks
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (repull_place_id IS NOT NULL);

ALTER POLICY listing_calendar_blocks_insert ON app.listing_calendar_blocks
    WITH CHECK (
        host_id = app.current_user_id()
        AND channel_booking_id IS NULL
        AND repull_place_id IS NULL
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id())
    );
ALTER POLICY listing_calendar_blocks_delete ON app.listing_calendar_blocks
    USING (host_id = app.current_user_id() AND channel_booking_id IS NULL AND repull_place_id IS NULL);

DROP TRIGGER listing_calendar_blocks_host_dates ON app.listing_calendar_blocks;
CREATE TRIGGER listing_calendar_blocks_host_dates
    BEFORE INSERT ON app.listing_calendar_blocks
    FOR EACH ROW
    WHEN (NEW.feed_id IS NULL AND NEW.channel_booking_id IS NULL AND NEW.repull_place_id IS NULL)
    EXECUTE FUNCTION app.keep_host_blocks_off_bookings();

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.keep_host_blocks_off_bookings()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM app.lock_listing_calendar(NEW.listing_id);
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = NEW.listing_id
          AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'a booking is already on those dates' USING ERRCODE = 'exclusion_violation';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks o
        WHERE o.listing_id = NEW.listing_id
          AND o.feed_id IS NULL
          AND o.channel_booking_id IS NULL
          AND o.repull_place_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.calendar_export(link_token text, earliest_checkout date)
RETURNS TABLE (booking_id uuid, starts_on date, ends_on date, created_at timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT held.id, held.starts_on, held.ends_on, held.created_at
    FROM app.listing_calendar_links k
    LEFT JOIN (
        SELECT b.id, b.listing_id, b.starts_on, b.ends_on, b.created_at
        FROM app.bookings b
        WHERE b.status IN ('requested', 'pending', 'confirmed')
        UNION ALL
        SELECT c.id, c.listing_id, c.starts_on, c.ends_on, c.created_at
        FROM app.listing_calendar_blocks c
        WHERE c.feed_id IS NULL AND c.repull_place_id IS NULL
    ) held
      ON held.listing_id = k.listing_id
     AND held.ends_on >= earliest_checkout
    WHERE k.token = link_token
    ORDER BY held.starts_on
    LIMIT 1000
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.link_repull_place(target_listing uuid, new_place bigint, place_connected boolean)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    INSERT INTO app.repull_places AS p (listing_id, host_id, place_id, connected)
    SELECT l.id, l.host_id, new_place, place_connected
    FROM app.listings l
    WHERE l.id = target_listing AND l.host_id = app.current_user_id() AND l.currency = 'USD'
    ON CONFLICT (listing_id) DO UPDATE SET connected = excluded.connected
    WHERE p.host_id = excluded.host_id AND p.place_id = excluded.place_id;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'that listing cannot be linked to that Repull place' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.link_repull_place(uuid, bigint, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.link_repull_place(uuid, bigint, boolean) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.repull_place_of(target_listing uuid)
RETURNS TABLE (host_id uuid, place_id bigint)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.host_id, p.place_id FROM app.repull_places p WHERE p.listing_id = target_listing
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.repull_place_of(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_place_of(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.claim_repull_places(only_listing uuid, not_checked_since timestamptz, batch_size integer)
RETURNS TABLE (claimed_listing uuid, claimed_host uuid, claimed_place bigint, claimed_lease uuid)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.repull_places p
    SET lease = gen_random_uuid(),
        leased_until = clock_timestamp() + interval '90 seconds',
        checked_at = clock_timestamp()
    WHERE p.listing_id IN (
        SELECT due.listing_id
        FROM app.repull_places due
        JOIN app.listings l ON l.id = due.listing_id
        WHERE (due.leased_until IS NULL OR due.leased_until < clock_timestamp())
          AND l.archived_at IS NULL
          AND NOT app.account_is_deleted(due.host_id)
          AND (
              due.listing_id = only_listing
              OR (
                  only_listing IS NULL
                  AND due.inactive_at IS NULL
                  AND (due.checked_at IS NULL OR due.checked_at < not_checked_since)
              )
              OR (
                  only_listing IS NULL
                  AND due.sync_asked_at IS NOT NULL
                  AND (
                      due.checked_at IS NULL
                      OR due.checked_at < due.sync_asked_at
                      OR due.checked_at < clock_timestamp() - interval '30 minutes'
                  )
              )
          )
        ORDER BY due.checked_at NULLS FIRST
        LIMIT least(greatest(batch_size, 1), 100)
        FOR UPDATE OF due SKIP LOCKED
    )
    RETURNING p.listing_id, p.host_id, p.place_id, p.lease
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_repull_places(uuid, timestamptz, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_repull_places(uuid, timestamptz, integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.ask_repull_sync(target_listing uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_places p SET sync_asked_at = clock_timestamp() WHERE p.listing_id = target_listing;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'that listing is not linked to Repull' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.ask_repull_sync(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.ask_repull_sync(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.receive_repull_event(new_event text, kind text, about_place bigint)
RETURNS uuid
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    listing_to_sync uuid;
BEGIN
    INSERT INTO app.repull_events (event_id, event_type, place_id)
    VALUES (new_event, kind, about_place)
    ON CONFLICT (event_id) DO NOTHING;
    IF NOT FOUND THEN
        RETURN NULL;
    END IF;
    UPDATE app.repull_places p SET sync_asked_at = clock_timestamp()
    WHERE p.place_id = about_place
    RETURNING p.listing_id INTO listing_to_sync;
    RETURN listing_to_sync;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.receive_repull_event(text, text, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.receive_repull_event(text, text, bigint) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.replace_repull_blocks(
    target_listing uuid,
    held_lease uuid,
    block_starts date[],
    block_ends date[],
    place_inactive boolean
)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    linked record;
BEGIN
    PERFORM app.lock_listing_calendar(target_listing);
    UPDATE app.repull_places p
    SET lease = NULL, leased_until = NULL, last_error = NULL, synced_at = clock_timestamp(),
        sync_asked_at = CASE WHEN p.sync_asked_at > p.checked_at THEN p.sync_asked_at END,
        inactive_at = CASE WHEN place_inactive THEN coalesce(p.inactive_at, clock_timestamp()) END
    WHERE p.listing_id = target_listing AND p.lease = held_lease AND p.leased_until > clock_timestamp()
    RETURNING p.host_id, p.place_id INTO linked;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull sync moved on' USING ERRCODE = 'BG002';
    END IF;

    DELETE FROM app.listing_calendar_blocks b
    WHERE b.listing_id = target_listing AND b.repull_place_id IS NOT NULL;
    INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on, repull_place_id)
    SELECT gen_random_uuid(), target_listing, linked.host_id, closed.starts_on, closed.ends_on, linked.place_id
    FROM unnest(block_starts, block_ends) AS closed (starts_on, ends_on);
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.replace_repull_blocks(uuid, uuid, date[], date[], boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.replace_repull_blocks(uuid, uuid, date[], date[], boolean) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_repull_sync_failure(target_listing uuid, held_lease uuid, problem text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_places p
    SET lease = NULL, leased_until = NULL, last_error = left(problem, 500)
    WHERE p.listing_id = target_listing AND p.lease = held_lease;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull sync moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_repull_sync_failure(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_repull_sync_failure(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.repull_own_stays(target_listing uuid)
RETURNS TABLE (starts_on date, ends_on date)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.starts_on, b.ends_on
    FROM app.repull_sends s
    JOIN app.bookings b ON b.id = s.booking_id
    WHERE b.listing_id = target_listing
      AND s.state IN ('sending', 'sent')
      AND s.cancel_due_at IS NULL
      AND b.status NOT IN ('declined', 'cancelled')
    ORDER BY b.starts_on
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.repull_own_stays(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_own_stays(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.claim_repull_send(target_booking uuid, new_lease uuid)
RETURNS TABLE (
    outcome text,
    send_state text,
    place_id bigint,
    place_connected boolean,
    send_key text,
    key_expired boolean,
    asked_at timestamptz,
    asked_long_ago boolean,
    surely_made boolean,
    reservation_id bigint,
    cancel_due boolean,
    cancelled_before boolean,
    booking_status text,
    listing_id uuid,
    guest_id uuid,
    starts_on date,
    ends_on date
)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    taken boolean;
BEGIN
    SELECT s.state, s.place_id,
           EXISTS (SELECT 1 FROM app.repull_places p WHERE p.place_id = s.place_id AND p.connected),
           s.send_key, s.key_made_at < clock_timestamp() - interval '23 hours',
           s.asked_at, coalesce(s.asked_at < clock_timestamp() - interval '5 minutes', false), s.surely_made,
           s.reservation_id, s.cancel_due_at IS NOT NULL, s.past_reservations <> '{}',
           coalesce(s.lease <> new_lease AND s.leased_until > clock_timestamp(), false)
    INTO send_state, place_id, place_connected, send_key, key_expired, asked_at, asked_long_ago, surely_made,
         reservation_id, cancel_due, cancelled_before, taken
    FROM app.repull_sends s
    WHERE s.booking_id = target_booking
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    SELECT b.status, b.listing_id, b.guest_id, b.starts_on, b.ends_on
    INTO STRICT booking_status, listing_id, guest_id, starts_on, ends_on
    FROM app.bookings b WHERE b.id = target_booking;
    IF taken THEN
        outcome := 'busy';
    ELSE
        outcome := 'claimed';
        UPDATE app.repull_sends s
        SET lease = new_lease, leased_until = clock_timestamp() + interval '90 seconds'
        WHERE s.booking_id = target_booking AND s.state IN ('sending', 'sent');
    END IF;
    RETURN NEXT;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_repull_send(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_repull_send(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.save_repull_send(target_booking uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    INSERT INTO app.repull_sends (booking_id, place_id, send_key)
    SELECT b.id, p.place_id, 'repull-booking-' || b.id || '-1'
    FROM app.bookings b
    JOIN app.repull_places p ON p.listing_id = b.listing_id
    WHERE b.id = target_booking AND b.status = 'requested'
    ON CONFLICT (booking_id) DO NOTHING;
    IF FOUND THEN
        RETURN;
    END IF;
    PERFORM 1 FROM app.repull_sends s WHERE s.booking_id = target_booking FOR UPDATE;
    UPDATE app.repull_sends s
    SET wanted_at = clock_timestamp()
    FROM app.bookings b
    WHERE s.booking_id = target_booking AND b.id = s.booking_id AND b.status = 'requested'
      AND s.state IN ('sending', 'sent');
    IF FOUND THEN
        RETURN;
    END IF;
    UPDATE app.repull_sends s
    SET state = 'sending', place_id = p.place_id,
        key_number = s.key_number + 1,
        send_key = 'repull-booking-' || s.booking_id || '-' || (s.key_number + 1),
        key_made_at = clock_timestamp(), wanted_at = clock_timestamp(),
        asked_at = NULL, surely_made = false,
        past_reservations = CASE
            WHEN s.reservation_id IS NULL THEN s.past_reservations
            ELSE s.past_reservations || s.reservation_id
        END,
        reservation_id = NULL, sent_at = NULL, cancelled_at = NULL, dropped_at = NULL, cancel_due_at = NULL,
        lease = NULL, leased_until = NULL, failures = 0, retry_at = clock_timestamp(), last_error = NULL
    FROM app.bookings b
    JOIN app.repull_places p ON p.listing_id = b.listing_id
    WHERE s.booking_id = target_booking AND b.id = s.booking_id AND b.status = 'requested'
      AND s.state IN ('cancelled', 'dropped');
    IF NOT FOUND THEN
        RAISE EXCEPTION 'that booking cannot be sent to Repull' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.save_repull_send(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.save_repull_send(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.repull_dates_blocked(target_booking uuid)
RETURNS TABLE (by_repull boolean, by_others boolean)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT coalesce(bool_or(c.repull_place_id IS NOT NULL), false),
           coalesce(bool_or(c.repull_place_id IS NULL), false)
    FROM app.bookings b
    JOIN app.listing_calendar_blocks c ON c.listing_id = b.listing_id
     AND daterange(c.starts_on, c.ends_on, '[)') && daterange(b.starts_on, b.ends_on, '[)')
    WHERE b.id = target_booking
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.repull_dates_blocked(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_dates_blocked(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.repull_leftovers(target_booking uuid)
RETURNS TABLE (leftover_booking uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT other.booking_id
    FROM app.repull_sends mine
    JOIN app.bookings b ON b.id = mine.booking_id
    JOIN app.repull_sends other ON other.place_id = mine.place_id AND other.booking_id <> mine.booking_id
    JOIN app.bookings o ON o.id = other.booking_id
    WHERE mine.booking_id = target_booking
      AND other.state IN ('sending', 'sent')
      AND (other.cancel_due_at IS NOT NULL OR o.status IN ('declined', 'cancelled'))
      AND daterange(o.starts_on, o.ends_on, '[)') && daterange(b.starts_on, b.ends_on, '[)')
    ORDER BY other.booking_id
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.repull_leftovers(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_leftovers(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.unused_repull_reservations(candidates bigint[])
RETURNS TABLE (unused bigint)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.id
    FROM unnest(candidates) AS c (id)
    WHERE NOT EXISTS (
        SELECT 1 FROM app.repull_sends s WHERE s.reservation_id = c.id OR c.id = ANY (s.past_reservations)
    )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.unused_repull_reservations(bigint[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.unused_repull_reservations(bigint[]) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.mark_repull_asked(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET asked_at = clock_timestamp()
    FROM app.bookings b
    WHERE s.booking_id = target_booking AND b.id = s.booking_id AND b.status = 'requested'
      AND s.lease = held_lease AND s.leased_until > clock_timestamp()
      AND s.state = 'sending' AND s.cancel_due_at IS NULL AND NOT s.surely_made
      AND s.key_made_at > clock_timestamp() - interval '23 hours';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.mark_repull_asked(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.mark_repull_asked(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.take_back_repull_ask(target_booking uuid, held_lease uuid, asked_before timestamptz)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET asked_at = asked_before
    WHERE s.booking_id = target_booking AND s.lease = held_lease AND s.state = 'sending' AND NOT s.surely_made;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.take_back_repull_ask(uuid, uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.take_back_repull_ask(uuid, uuid, timestamptz) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.mark_repull_surely_made(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET surely_made = true
    WHERE s.booking_id = target_booking AND s.lease = held_lease AND s.state = 'sending'
      AND s.asked_at IS NOT NULL;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.mark_repull_surely_made(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.mark_repull_surely_made(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.renew_repull_send_key(target_booking uuid, held_lease uuid)
RETURNS text
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    new_key text;
BEGIN
    UPDATE app.repull_sends s
    SET key_number = s.key_number + 1,
        send_key = 'repull-booking-' || s.booking_id || '-' || (s.key_number + 1),
        key_made_at = clock_timestamp()
    WHERE s.booking_id = target_booking AND s.lease = held_lease AND s.leased_until > clock_timestamp()
      AND s.state = 'sending' AND NOT s.surely_made
      AND (s.asked_at IS NULL OR s.key_made_at < clock_timestamp() - interval '23 hours')
    RETURNING s.send_key INTO new_key;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
    RETURN new_key;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.renew_repull_send_key(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.renew_repull_send_key(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_repull_sent(target_booking uuid, held_lease uuid, new_reservation bigint)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET state = 'sent', reservation_id = new_reservation, sent_at = coalesce(s.sent_at, clock_timestamp()),
        lease = NULL, leased_until = NULL, failures = 0, retry_at = clock_timestamp(), last_error = NULL
    WHERE s.booking_id = target_booking AND s.lease = held_lease
      AND (s.state = 'sending' OR (s.state = 'sent' AND s.reservation_id = new_reservation));
    IF NOT FOUND AND NOT EXISTS (
        SELECT 1 FROM app.repull_sends s
        WHERE s.booking_id = target_booking AND s.state IN ('sent', 'cancelled')
          AND s.reservation_id = new_reservation
    ) THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_repull_sent(uuid, uuid, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_repull_sent(uuid, uuid, bigint) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_repull_refused(target_booking uuid, held_lease uuid, reason text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (SELECT 1 FROM app.repull_sends s WHERE s.booking_id = target_booking AND s.state = 'refused') THEN
        RETURN;
    END IF;
    PERFORM 1 FROM app.bookings b WHERE b.id = target_booking AND b.status = 'requested' FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
    UPDATE app.repull_sends s
    SET state = 'refused', refused_at = clock_timestamp(), last_error = left(reason, 500),
        lease = NULL, leased_until = NULL
    WHERE s.booking_id = target_booking AND s.lease = held_lease AND s.state = 'sending'
      AND s.cancel_due_at IS NULL AND NOT s.surely_made;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
    INSERT INTO app.booking_cancellations
        (booking_id, guest_id, host_id, listing_id, cancelled_by, amount_cents, refund_cents, refund_status)
    SELECT b.id, b.guest_id, l.host_id, l.id, 'dates_taken', 0, 0, 'none'
    FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
    WHERE b.id = target_booking;
    UPDATE app.bookings b SET status = 'cancelled' WHERE b.id = target_booking;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_repull_refused(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_repull_refused(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.ask_repull_cancel(target_booking uuid)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM 1 FROM app.repull_sends s WHERE s.booking_id = target_booking FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'that booking was never sent to Repull' USING ERRCODE = 'no_data_found';
    END IF;
    UPDATE app.repull_sends s
    SET cancel_due_at = clock_timestamp(), failures = 0, retry_at = clock_timestamp()
    FROM app.bookings b
    WHERE s.booking_id = target_booking AND b.id = s.booking_id AND b.status NOT IN ('confirmed', 'completed')
      AND s.state IN ('sending', 'sent') AND s.cancel_due_at IS NULL;
    RETURN EXISTS (
        SELECT 1 FROM app.repull_sends s
        WHERE s.booking_id = target_booking AND s.state IN ('sending', 'sent') AND s.cancel_due_at IS NOT NULL
    );
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.ask_repull_cancel(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.ask_repull_cancel(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_repull_cancelled(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET state = 'cancelled', cancelled_at = clock_timestamp(),
        lease = NULL, leased_until = NULL, last_error = NULL
    WHERE s.booking_id = target_booking AND s.lease = held_lease AND s.state = 'sent';
    IF NOT FOUND AND NOT EXISTS (
        SELECT 1 FROM app.repull_sends s WHERE s.booking_id = target_booking AND s.state = 'cancelled'
    ) THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_repull_cancelled(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_repull_cancelled(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.drop_repull_send(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET state = 'dropped', dropped_at = clock_timestamp(),
        lease = NULL, leased_until = NULL, last_error = NULL
    FROM app.bookings b
    WHERE s.booking_id = target_booking AND b.id = s.booking_id AND s.lease = held_lease
      AND s.state = 'sending' AND NOT s.surely_made
      AND (s.cancel_due_at IS NOT NULL OR b.status IN ('declined', 'cancelled'))
      AND (s.asked_at IS NULL OR s.asked_at < clock_timestamp() - interval '5 minutes');
    IF NOT FOUND AND NOT EXISTS (
        SELECT 1 FROM app.repull_sends s WHERE s.booking_id = target_booking AND s.state = 'dropped'
    ) THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.drop_repull_send(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.drop_repull_send(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.free_repull_send(target_booking uuid, held_lease uuid, problem text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.repull_sends s
    SET lease = NULL, leased_until = NULL, last_error = left(problem, 500), failures = s.failures + 1,
        retry_at = clock_timestamp()
            + least(interval '1 minute' * power(2, least(s.failures, 10)), interval '6 hours')
    WHERE s.booking_id = target_booking AND s.lease = held_lease;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the Repull booking moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.free_repull_send(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.free_repull_send(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.repull_sends_due(batch_size integer)
RETURNS TABLE (due_booking uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT s.booking_id
    FROM app.repull_sends s
    JOIN app.bookings b ON b.id = s.booking_id
    WHERE (s.leased_until IS NULL OR s.leased_until < clock_timestamp())
      AND s.retry_at <= clock_timestamp()
      AND s.state IN ('sending', 'sent')
      AND (
          s.cancel_due_at IS NOT NULL
          OR b.status IN ('declined', 'cancelled')
          OR (b.status = 'requested' AND s.wanted_at < clock_timestamp() - interval '5 minutes')
      )
    ORDER BY s.retry_at, s.booking_id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.repull_sends_due(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_sends_due(integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.refuse_confirming_before_repull()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    reserved boolean;
BEGIN
    SELECT s.state = 'sent' AND s.cancel_due_at IS NULL INTO reserved
    FROM app.repull_sends s
    WHERE s.booking_id = NEW.id
    FOR UPDATE;
    IF FOUND AND NOT reserved THEN
        RAISE EXCEPTION 'that booking is not held at Repull' USING ERRCODE = 'BG002';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.refuse_confirming_before_repull() FROM PUBLIC;

CREATE TRIGGER bookings_wait_for_repull
    BEFORE UPDATE OF status ON app.bookings
    FOR EACH ROW
    WHEN (NEW.status = 'confirmed' AND OLD.status <> 'confirmed')
    EXECUTE FUNCTION app.refuse_confirming_before_repull();

-- +goose Down

-- +goose StatementBegin
DO $undo$
BEGIN
    LOCK TABLE app.repull_sends IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT 1 FROM app.repull_sends) THEN
        RAISE EXCEPTION 'bookings were sent to Repull, so their records cannot be removed';
    END IF;

DROP TRIGGER bookings_wait_for_repull ON app.bookings;
DROP FUNCTION app.refuse_confirming_before_repull();
DROP FUNCTION app.repull_sends_due(integer);
DROP FUNCTION app.free_repull_send(uuid, uuid, text);
DROP FUNCTION app.drop_repull_send(uuid, uuid);
DROP FUNCTION app.record_repull_cancelled(uuid, uuid);
DROP FUNCTION app.ask_repull_cancel(uuid);
DROP FUNCTION app.record_repull_refused(uuid, uuid, text);
DROP FUNCTION app.record_repull_sent(uuid, uuid, bigint);
DROP FUNCTION app.renew_repull_send_key(uuid, uuid);
DROP FUNCTION app.mark_repull_surely_made(uuid, uuid);
DROP FUNCTION app.take_back_repull_ask(uuid, uuid, timestamptz);
DROP FUNCTION app.mark_repull_asked(uuid, uuid);
DROP FUNCTION app.unused_repull_reservations(bigint[]);
DROP FUNCTION app.repull_leftovers(uuid);
DROP FUNCTION app.repull_dates_blocked(uuid);
DROP FUNCTION app.save_repull_send(uuid);
DROP FUNCTION app.claim_repull_send(uuid, uuid);
DROP FUNCTION app.repull_own_stays(uuid);
DROP FUNCTION app.record_repull_sync_failure(uuid, uuid, text);
DROP FUNCTION app.replace_repull_blocks(uuid, uuid, date[], date[], boolean);
DROP FUNCTION app.receive_repull_event(text, text, bigint);
DROP FUNCTION app.ask_repull_sync(uuid);
DROP FUNCTION app.claim_repull_places(uuid, timestamptz, integer);
DROP FUNCTION app.repull_place_of(uuid);
DROP FUNCTION app.link_repull_place(uuid, bigint, boolean);

ALTER TABLE app.booking_cancellations NO FORCE ROW LEVEL SECURITY;
UPDATE app.booking_cancellations SET cancelled_by = 'team' WHERE cancelled_by = 'dates_taken';
ALTER TABLE app.booking_cancellations FORCE ROW LEVEL SECURITY;
DROP POLICY bookings_dates_taken ON app.bookings;
DROP POLICY booking_cancellations_dates_taken ON app.booking_cancellations;
ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_cancelled_by_check,
    ADD CONSTRAINT booking_cancellations_cancelled_by_check
        CHECK (cancelled_by IN ('guest', 'host', 'expired', 'team', 'payment_failed'));

DELETE FROM app.listing_calendar_blocks WHERE repull_place_id IS NOT NULL;

CREATE OR REPLACE FUNCTION app.calendar_export(link_token text, earliest_checkout date)
RETURNS TABLE (booking_id uuid, starts_on date, ends_on date, created_at timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT held.id, held.starts_on, held.ends_on, held.created_at
    FROM app.listing_calendar_links k
    LEFT JOIN (
        SELECT b.id, b.listing_id, b.starts_on, b.ends_on, b.created_at
        FROM app.bookings b
        WHERE b.status IN ('requested', 'pending', 'confirmed')
        UNION ALL
        SELECT c.id, c.listing_id, c.starts_on, c.ends_on, c.created_at
        FROM app.listing_calendar_blocks c
        WHERE c.feed_id IS NULL
    ) held
      ON held.listing_id = k.listing_id
     AND held.ends_on >= earliest_checkout
    WHERE k.token = link_token
    ORDER BY held.starts_on
    LIMIT 1000
$$;

CREATE OR REPLACE FUNCTION app.keep_host_blocks_off_bookings()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM app.lock_listing_calendar(NEW.listing_id);
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = NEW.listing_id
          AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'a booking is already on those dates' USING ERRCODE = 'exclusion_violation';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks o
        WHERE o.listing_id = NEW.listing_id
          AND o.feed_id IS NULL
          AND o.channel_booking_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;

DROP TRIGGER listing_calendar_blocks_host_dates ON app.listing_calendar_blocks;
CREATE TRIGGER listing_calendar_blocks_host_dates
    BEFORE INSERT ON app.listing_calendar_blocks
    FOR EACH ROW WHEN (NEW.feed_id IS NULL AND NEW.channel_booking_id IS NULL)
    EXECUTE FUNCTION app.keep_host_blocks_off_bookings();

ALTER POLICY listing_calendar_blocks_delete ON app.listing_calendar_blocks
    USING (host_id = app.current_user_id() AND channel_booking_id IS NULL);
ALTER POLICY listing_calendar_blocks_insert ON app.listing_calendar_blocks
    WITH CHECK (
        host_id = app.current_user_id()
        AND channel_booking_id IS NULL
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id())
    );
DROP POLICY listing_calendar_blocks_repull_insert ON app.listing_calendar_blocks;

DROP INDEX app.listing_calendar_blocks_repull_idx;
ALTER TABLE app.listing_calendar_blocks
    DROP CONSTRAINT listing_calendar_blocks_one_source,
    ADD CONSTRAINT listing_calendar_blocks_one_source CHECK (feed_id IS NULL OR channel_booking_id IS NULL),
    DROP CONSTRAINT listing_calendar_blocks_repull_place_fkey,
    DROP COLUMN repull_place_id;

DROP TABLE app.repull_events;
DROP TABLE app.repull_sends;
DROP TABLE app.repull_places;
END
$undo$;
-- +goose StatementEnd
