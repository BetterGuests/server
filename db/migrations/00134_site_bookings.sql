-- +goose Up

CREATE TABLE app.site_bookings (
    id             uuid        PRIMARY KEY DEFAULT gen_random_uuid(),
    listing_id     uuid        NOT NULL REFERENCES app.listings (id),
    host_id        uuid        NOT NULL REFERENCES app.accounts (id),
    guest_id       uuid        NOT NULL REFERENCES app.accounts (id),
    starts_on      date        NOT NULL,
    ends_on        date        NOT NULL,
    status         text        NOT NULL DEFAULT 'opened'
        CHECK (status IN ('opened', 'booked', 'cancelled', 'missed')),
    reservation_id bigint      UNIQUE CHECK (reservation_id > 0),
    total_cents    bigint      CHECK (total_cents > 0),
    opened_at      timestamptz NOT NULL DEFAULT now(),
    checked_at     timestamptz,
    booked_at      timestamptz,
    cancelled_at   timestamptz,
    CHECK (ends_on > starts_on),
    CHECK ((status IN ('booked', 'cancelled')) = (reservation_id IS NOT NULL)),
    CHECK ((status IN ('booked', 'cancelled')) = (booked_at IS NOT NULL)),
    CHECK ((status = 'cancelled') = (cancelled_at IS NOT NULL)),
    CHECK (total_cents IS NULL OR reservation_id IS NOT NULL)
);

CREATE UNIQUE INDEX site_bookings_one_open_idx
    ON app.site_bookings (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'booked');
CREATE INDEX site_bookings_listing_idx ON app.site_bookings (listing_id);
CREATE INDEX site_bookings_host_idx ON app.site_bookings (host_id, booked_at DESC);
CREATE INDEX site_bookings_check_idx
    ON app.site_bookings ((coalesce(checked_at, opened_at))) WHERE status IN ('opened', 'booked');

ALTER TABLE app.site_bookings ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.site_bookings FORCE ROW LEVEL SECURITY;

CREATE POLICY site_bookings_select ON app.site_bookings
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY site_bookings_migrator_select ON app.site_bookings
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY site_bookings_migrator_insert ON app.site_bookings
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY site_bookings_migrator_update ON app.site_bookings
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

GRANT SELECT ON app.site_bookings TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.open_site_booking(target_listing uuid, stay_starts date, stay_ends date)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.site_bookings AS s (listing_id, host_id, guest_id, starts_on, ends_on)
    SELECT l.id, l.host_id, app.current_user_id(), stay_starts, stay_ends
    FROM app.listings l
    WHERE l.id = target_listing AND l.host_id <> app.current_user_id()
    ON CONFLICT (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'booked')
    DO UPDATE SET opened_at = now()
    WHERE s.status = 'opened'
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.claim_site_booking()
RETURNS TABLE (
    claimed_id uuid, claimed_listing uuid, claimed_host uuid, claimed_guest uuid,
    claimed_starts date, claimed_ends date, claimed_reservation bigint, last_look boolean, before_stay boolean
)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET checked_at = clock_timestamp()
    WHERE s.id = (
        SELECT due.id
        FROM app.site_bookings due
        WHERE (
              due.status = 'opened'
              AND coalesce(due.checked_at, due.opened_at) < clock_timestamp() - CASE
                  WHEN due.opened_at > clock_timestamp() - interval '3 hours' THEN interval '10 minutes'
                  WHEN due.opened_at > clock_timestamp() - interval '3 days' THEN interval '3 hours'
                  ELSE interval '1 day'
              END
          ) OR (
              due.status = 'booked'
              AND due.starts_on >= current_date - 7
              AND due.checked_at < clock_timestamp() - interval '1 day'
          )
        ORDER BY coalesce(due.checked_at, due.opened_at)
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.listing_id, s.host_id, s.guest_id, s.starts_on, s.ends_on, s.reservation_id,
        s.starts_on < current_date - 1 OR s.opened_at < clock_timestamp() - interval '30 days',
        s.starts_on >= current_date
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.record_site_booking(target uuid, found_reservation bigint, found_total bigint)
RETURNS bigint
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    kept_total bigint;
BEGIN
    UPDATE app.site_bookings s
    SET status = 'booked', reservation_id = found_reservation,
        booked_at = coalesce(s.booked_at, clock_timestamp()),
        total_cents = coalesce(s.total_cents, found_total)
    WHERE s.id = target
      AND (s.status = 'opened' OR (s.status = 'booked' AND s.reservation_id = found_reservation))
    RETURNING s.total_cents INTO kept_total;
    RETURN kept_total;
EXCEPTION WHEN unique_violation THEN
    RETURN NULL;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.end_site_booking(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET status = CASE s.status WHEN 'booked' THEN 'cancelled' ELSE 'missed' END,
        cancelled_at = CASE s.status WHEN 'booked' THEN clock_timestamp() END
    WHERE s.id = target AND s.status IN ('opened', 'booked')
$$;
-- +goose StatementEnd

ALTER TABLE app.host_fee_charges DROP CONSTRAINT host_fee_charges_booking_id_fkey;

-- +goose StatementBegin
CREATE FUNCTION app.host_fee_needs_a_booking()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM app.bookings b WHERE b.id = NEW.booking_id)
       AND NOT EXISTS (
           SELECT 1 FROM app.site_bookings s
           WHERE s.id = NEW.booking_id AND s.host_id = NEW.host_id AND s.status = 'booked'
       )
    THEN
        RAISE EXCEPTION 'a host fee needs a booking' USING ERRCODE = 'foreign_key_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

CREATE TRIGGER host_fee_charges_need_a_booking
    BEFORE INSERT ON app.host_fee_charges
    FOR EACH ROW EXECUTE FUNCTION app.host_fee_needs_a_booking();

REVOKE ALL ON FUNCTION app.open_site_booking(uuid, date, date) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.record_site_booking(uuid, bigint, bigint) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.end_site_booking(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.host_fee_needs_a_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_site_booking(uuid, date, date) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.record_site_booking(uuid, bigint, bigint) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.end_site_booking(uuid) TO __APP_ROLE__;

-- +goose Down

DROP TRIGGER host_fee_charges_need_a_booking ON app.host_fee_charges;
DROP FUNCTION app.host_fee_needs_a_booking();
ALTER TABLE app.host_fee_charges
    ADD CONSTRAINT host_fee_charges_booking_id_fkey
        FOREIGN KEY (booking_id) REFERENCES app.bookings (id) NOT VALID;
DROP FUNCTION app.end_site_booking(uuid);
DROP FUNCTION app.record_site_booking(uuid, bigint, bigint);
DROP FUNCTION app.claim_site_booking();
DROP FUNCTION app.open_site_booking(uuid, date, date);
DROP TABLE app.site_bookings;
