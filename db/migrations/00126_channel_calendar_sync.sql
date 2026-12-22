-- +goose Up

CREATE POLICY host_payment_merchants_migrator_select ON app.host_payment_merchants
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY host_payment_merchants_migrator_update ON app.host_payment_merchants
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY listing_channel_properties_migrator_select ON app.listing_channel_properties
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY listing_channel_properties_migrator_update ON app.listing_channel_properties
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY channel_booking_revisions_migrator_select ON app.channel_booking_revisions
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY channel_booking_revisions_migrator_insert ON app.channel_booking_revisions
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);

CREATE POLICY listing_night_rates_migrator_select ON app.listing_night_rates
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

ALTER TABLE app.channel_booking_revisions
    ADD COLUMN revised_at timestamptz NOT NULL DEFAULT now(),
    ALTER COLUMN amount_cents DROP NOT NULL,
    ALTER COLUMN currency DROP NOT NULL;

CREATE INDEX channel_booking_revisions_booking_idx
    ON app.channel_booking_revisions (listing_id, booking_id, revised_at DESC);

ALTER TABLE app.listing_channel_properties
    ADD COLUMN bookings_taken   bigint      NOT NULL DEFAULT 0,
    ADD COLUMN sent_fingerprint text,
    ADD COLUMN checked_at       timestamptz NOT NULL DEFAULT '-infinity',
    ADD COLUMN retry_at         timestamptz NOT NULL DEFAULT '-infinity',
    ADD COLUMN failures         integer     NOT NULL DEFAULT 0,
    ADD COLUMN held_for         text[]      NOT NULL DEFAULT '{}',
    ADD COLUMN lease            uuid,
    ADD COLUMN leased_until     timestamptz,
    ADD CONSTRAINT listing_channel_properties_lease_shape CHECK ((lease IS NULL) = (leased_until IS NULL));

ALTER TABLE app.listing_calendar_blocks
    ADD COLUMN channel_booking_id text CHECK (length(channel_booking_id) BETWEEN 1 AND 200),
    ADD CONSTRAINT listing_calendar_blocks_one_source CHECK (feed_id IS NULL OR channel_booking_id IS NULL);

CREATE UNIQUE INDEX listing_calendar_blocks_channel_booking_idx
    ON app.listing_calendar_blocks (listing_id, channel_booking_id)
    WHERE channel_booking_id IS NOT NULL;

CREATE POLICY listing_calendar_blocks_migrator_insert ON app.listing_calendar_blocks
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (channel_booking_id IS NOT NULL);

ALTER POLICY listing_calendar_blocks_insert ON app.listing_calendar_blocks
    WITH CHECK (
        host_id = app.current_user_id()
        AND channel_booking_id IS NULL
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id())
    );
ALTER POLICY listing_calendar_blocks_delete ON app.listing_calendar_blocks
    USING (host_id = app.current_user_id() AND channel_booking_id IS NULL);

DROP TRIGGER listing_calendar_blocks_host_dates ON app.listing_calendar_blocks;
CREATE TRIGGER listing_calendar_blocks_host_dates
    BEFORE INSERT ON app.listing_calendar_blocks
    FOR EACH ROW WHEN (NEW.feed_id IS NULL AND NEW.channel_booking_id IS NULL)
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
          AND b.status IN ('requested', 'pending', 'confirmed')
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
-- +goose StatementEnd

DROP FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer);

-- +goose StatementBegin
CREATE FUNCTION app.record_channel_booking_revision(
    target_property text,
    target_revision text,
    target_booking text,
    revision_status text,
    revision_channel text,
    revision_code text,
    revision_arrival date,
    revision_departure date,
    revision_amount_cents bigint,
    revision_currency text,
    revision_adults integer,
    revision_children integer,
    revision_infants integer,
    revision_revised_at timestamptz
)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    linked record;
    latest record;
BEGIN
    SELECT p.listing_id, p.host_id INTO linked
    FROM app.listing_channel_properties p
    WHERE p.property_id = target_property;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    PERFORM app.lock_listing_calendar(linked.listing_id);

    UPDATE app.listing_channel_properties p SET held_for = array_remove(p.held_for, target_revision)
    WHERE p.listing_id = linked.listing_id AND target_revision = ANY (p.held_for);

    INSERT INTO app.channel_booking_revisions (
        revision_id, booking_id, listing_id, host_id, status, channel, reservation_code,
        arrival_date, departure_date, amount_cents, currency, adults, children, infants, revised_at
    )
    VALUES (
        target_revision, target_booking, linked.listing_id, linked.host_id, revision_status,
        left(revision_channel, 100), left(revision_code, 200), revision_arrival, revision_departure,
        revision_amount_cents, upper(revision_currency), revision_adults, revision_children,
        revision_infants, coalesce(revision_revised_at, now())
    )
    ON CONFLICT (revision_id) DO NOTHING;
    IF NOT FOUND THEN
        RETURN true;
    END IF;

    SELECT r.status, r.arrival_date, r.departure_date INTO latest
    FROM app.channel_booking_revisions r
    WHERE r.listing_id = linked.listing_id AND r.booking_id = target_booking
    ORDER BY r.revised_at DESC, (r.status = 'cancelled') DESC, r.revision_id DESC
    LIMIT 1;

    DELETE FROM app.listing_calendar_blocks b
    WHERE b.listing_id = linked.listing_id AND b.channel_booking_id = target_booking;
    IF latest.status <> 'cancelled' THEN
        INSERT INTO app.listing_calendar_blocks
            (id, listing_id, host_id, starts_on, ends_on, channel_booking_id)
        VALUES
            (gen_random_uuid(), linked.listing_id, linked.host_id, latest.arrival_date,
             latest.departure_date, target_booking);
    END IF;

    UPDATE app.listing_channel_properties p SET bookings_taken = p.bookings_taken + 1
    WHERE p.listing_id = linked.listing_id;
    RETURN true;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer, timestamptz) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.hold_channel_property(target_property text, target_revision text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.listing_channel_properties p SET held_for = array_append(p.held_for, target_revision)
    WHERE p.property_id = target_property AND NOT target_revision = ANY (p.held_for)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.hold_channel_property(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.hold_channel_property(text, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.channel_calendar(target_listing uuid)
RETURNS TABLE (nights date[], sellable boolean[], prices_cents integer[])
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH place AS MATERIALIZED (
        SELECT l.id, l.nightly_price_cents,
            (now() AT TIME ZONE l.time_zone)::date AS tonight,
            app.listing_open_for_booking(l.id) AND NOT EXISTS (
                SELECT 1 FROM app.listing_pms_properties m
                JOIN app.host_pms_connections h ON h.host_id = m.host_id AND h.provider = m.provider
                WHERE m.listing_id = l.id
            ) AS is_open
        FROM app.listings l
        WHERE l.id = target_listing
    ),
    taken AS MATERIALIZED (
        SELECT b.starts_on, b.ends_on
        FROM app.bookings b, place
        WHERE b.listing_id = place.id
          AND b.ends_on > place.tonight
          AND b.starts_on < place.tonight + 365
          AND (
              b.status IN ('requested', 'pending', 'confirmed')
              OR EXISTS (
                  SELECT 1 FROM app.booking_cancellations x
                  WHERE x.booking_id = b.id AND x.cancelled_by = 'host'
              )
          )
        UNION
        SELECT c.starts_on, c.ends_on
        FROM app.listing_calendar_blocks c, place
        WHERE c.listing_id = place.id
          AND c.ends_on > place.tonight
          AND c.starts_on < place.tonight + 365
    ),
    calendar AS (
        SELECT place.tonight + step AS night,
            coalesce(r.price_cents, place.nightly_price_cents) AS price_cents,
            place.is_open AND NOT EXISTS (
                SELECT 1 FROM taken t
                WHERE t.starts_on <= place.tonight + step AND t.ends_on > place.tonight + step
            ) AS is_free
        FROM place
        CROSS JOIN generate_series(0, 364) AS step
        LEFT JOIN app.listing_night_rates r
            ON r.listing_id = place.id AND r.night = place.tonight + step
    )
    SELECT array_agg(c.night ORDER BY c.night),
        array_agg(c.is_free AND c.price_cents IS NOT NULL ORDER BY c.night),
        array_agg(c.price_cents ORDER BY c.night)
    FROM calendar c
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.channel_calendar(uuid) FROM PUBLIC;

-- +goose StatementBegin
CREATE FUNCTION app.claim_channel_calendars(only_listing uuid, most_changed integer, most_checked integer)
RETURNS TABLE (
    claimed_listing uuid,
    claimed_property text,
    claimed_room_type text,
    claimed_rate_plan text,
    claimed_lease uuid,
    held boolean,
    fingerprint text,
    nights date[],
    sellable boolean[],
    prices_cents integer[]
)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    candidate record;
    changed integer := 0;
BEGIN
    FOR candidate IN
        SELECT p.listing_id, p.property_id, p.room_type_id, p.rate_plan_id, p.bookings_taken,
            p.sent_fingerprint, p.held_for
        FROM app.listing_channel_properties p
        WHERE (p.leased_until IS NULL OR p.leased_until < now())
          AND (
              p.listing_id = only_listing
              OR (
                  only_listing IS NULL
                  AND p.checked_at < now() - interval '5 seconds'
                  AND p.retry_at <= now()
              )
          )
        ORDER BY p.checked_at
        LIMIT least(greatest(most_checked, 1), 100)
        FOR UPDATE SKIP LOCKED
    LOOP
        claimed_listing := candidate.listing_id;
        claimed_property := candidate.property_id;
        claimed_room_type := candidate.room_type_id;
        claimed_rate_plan := candidate.rate_plan_id;
        claimed_lease := NULL;
        held := cardinality(candidate.held_for) > 0;
        SELECT c.nights, c.sellable, c.prices_cents INTO nights, sellable, prices_cents
        FROM app.channel_calendar(candidate.listing_id) c;
        fingerprint := md5(concat_ws('|', candidate.bookings_taken, nights::text, sellable::text, prices_cents::text));
        IF only_listing IS NOT NULL OR fingerprint IS DISTINCT FROM candidate.sent_fingerprint THEN
            changed := changed + 1;
            claimed_lease := gen_random_uuid();
            UPDATE app.listing_channel_properties p
            SET checked_at = now(), sent_fingerprint = NULL,
                lease = claimed_lease, leased_until = now() + interval '90 seconds'
            WHERE p.listing_id = candidate.listing_id;
        ELSE
            nights := NULL;
            sellable := NULL;
            prices_cents := NULL;
            UPDATE app.listing_channel_properties p
            SET checked_at = now(), lease = NULL, leased_until = NULL
            WHERE p.listing_id = candidate.listing_id;
        END IF;
        RETURN NEXT;
        EXIT WHEN changed >= most_changed;
    END LOOP;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_channel_calendars(uuid, integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_channel_calendars(uuid, integer, integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.finish_channel_calendar(
    target_listing uuid,
    held_lease uuid,
    delivered_fingerprint text
)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.listing_channel_properties p
    SET lease = NULL,
        leased_until = NULL,
        sent_fingerprint = delivered_fingerprint,
        failures = CASE WHEN delivered_fingerprint IS NULL THEN least(p.failures + 1, 1000) ELSE 0 END,
        retry_at = CASE
            WHEN delivered_fingerprint IS NULL
                THEN now() + least(interval '15 seconds' * (p.failures + 1), interval '1 minute')
            ELSE now()
        END
    WHERE p.listing_id = target_listing AND p.lease = held_lease
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.finish_channel_calendar(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.finish_channel_calendar(uuid, uuid, text) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.finish_channel_calendar(uuid, uuid, text);
DROP FUNCTION app.claim_channel_calendars(uuid, integer, integer);
DROP FUNCTION app.channel_calendar(uuid);
DROP FUNCTION app.hold_channel_property(text, text);
DROP FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer, timestamptz);

-- +goose StatementBegin
CREATE FUNCTION app.record_channel_booking_revision(
    target_property text,
    target_revision text,
    target_booking text,
    revision_status text,
    revision_channel text,
    revision_code text,
    revision_arrival date,
    revision_departure date,
    revision_amount_cents bigint,
    revision_currency text,
    revision_adults integer,
    revision_children integer,
    revision_infants integer
)
RETURNS boolean
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH added AS (
        INSERT INTO app.channel_booking_revisions (
            revision_id, booking_id, listing_id, host_id, status, channel, reservation_code,
            arrival_date, departure_date, amount_cents, currency, adults, children, infants
        )
        SELECT target_revision, target_booking, p.listing_id, p.host_id, revision_status,
            left(revision_channel, 100), left(revision_code, 200), revision_arrival,
            revision_departure, revision_amount_cents, upper(revision_currency),
            revision_adults, revision_children, revision_infants
        FROM app.listing_channel_properties p
        WHERE p.property_id = target_property
        ON CONFLICT (revision_id) DO NOTHING
        RETURNING 1
    )
    SELECT EXISTS (SELECT 1 FROM added)
        OR EXISTS (SELECT 1 FROM app.channel_booking_revisions r WHERE r.revision_id = target_revision)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer) TO __APP_ROLE__;

DELETE FROM app.listing_calendar_blocks WHERE channel_booking_id IS NOT NULL;

DROP TRIGGER listing_calendar_blocks_host_dates ON app.listing_calendar_blocks;
CREATE TRIGGER listing_calendar_blocks_host_dates
    BEFORE INSERT ON app.listing_calendar_blocks
    FOR EACH ROW WHEN (NEW.feed_id IS NULL)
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
          AND b.status IN ('requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'a booking is already on those dates' USING ERRCODE = 'exclusion_violation';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks o
        WHERE o.listing_id = NEW.listing_id
          AND o.feed_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

ALTER POLICY listing_calendar_blocks_insert ON app.listing_calendar_blocks
    WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id())
    );
ALTER POLICY listing_calendar_blocks_delete ON app.listing_calendar_blocks
    USING (host_id = app.current_user_id());
DROP POLICY listing_calendar_blocks_migrator_insert ON app.listing_calendar_blocks;
DROP INDEX app.listing_calendar_blocks_channel_booking_idx;
ALTER TABLE app.listing_calendar_blocks
    DROP CONSTRAINT listing_calendar_blocks_one_source,
    DROP COLUMN channel_booking_id;

ALTER TABLE app.listing_channel_properties
    DROP CONSTRAINT listing_channel_properties_lease_shape,
    DROP COLUMN leased_until,
    DROP COLUMN lease,
    DROP COLUMN held_for,
    DROP COLUMN failures,
    DROP COLUMN retry_at,
    DROP COLUMN checked_at,
    DROP COLUMN sent_fingerprint,
    DROP COLUMN bookings_taken;

DROP INDEX app.channel_booking_revisions_booking_idx;
ALTER TABLE app.channel_booking_revisions NO FORCE ROW LEVEL SECURITY;
UPDATE app.channel_booking_revisions SET amount_cents = coalesce(amount_cents, 0), currency = coalesce(currency, 'XXX')
WHERE amount_cents IS NULL OR currency IS NULL;
ALTER TABLE app.channel_booking_revisions FORCE ROW LEVEL SECURITY;
ALTER TABLE app.channel_booking_revisions
    ALTER COLUMN amount_cents SET NOT NULL,
    ALTER COLUMN currency SET NOT NULL,
    DROP COLUMN revised_at;

DROP POLICY listing_night_rates_migrator_select ON app.listing_night_rates;
DROP POLICY channel_booking_revisions_migrator_insert ON app.channel_booking_revisions;
DROP POLICY channel_booking_revisions_migrator_select ON app.channel_booking_revisions;
DROP POLICY listing_channel_properties_migrator_update ON app.listing_channel_properties;
DROP POLICY listing_channel_properties_migrator_select ON app.listing_channel_properties;
DROP POLICY host_payment_merchants_migrator_update ON app.host_payment_merchants;
DROP POLICY host_payment_merchants_migrator_select ON app.host_payment_merchants;
