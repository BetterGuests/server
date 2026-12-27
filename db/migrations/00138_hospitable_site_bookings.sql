-- +goose Up

ALTER TABLE app.site_bookings
    DROP CONSTRAINT site_bookings_reservation_kept,
    DROP CONSTRAINT site_bookings_check4,
    ADD COLUMN hospitable_reservation_id text UNIQUE CHECK (length(hospitable_reservation_id) BETWEEN 1 AND 255),
    ADD CONSTRAINT site_bookings_reservation_kept
        CHECK (num_nonnulls(reservation_id, hospitable_reservation_id)
               = CASE WHEN status IN ('asked', 'booked', 'cancelled', 'denied') THEN 1 ELSE 0 END),
    ADD CONSTRAINT site_bookings_total_needs_reservation
        CHECK (total_cents IS NULL OR num_nonnulls(reservation_id, hospitable_reservation_id) = 1);

DROP FUNCTION app.claim_site_booking();
DROP FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date);

-- +goose StatementBegin
CREATE FUNCTION app.claim_site_booking()
RETURNS TABLE (
    claimed_id uuid, claimed_listing uuid, claimed_host uuid, claimed_guest uuid, claimed_status text,
    claimed_starts date, claimed_ends date, claimed_reservation bigint, claimed_hospitable text, sent_at timestamptz,
    held_until timestamptz, last_look boolean, before_stay boolean, watched boolean
)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET checked_at = clock_timestamp(), look_at = clock_timestamp() + interval '15 minutes'
    WHERE s.id = (
        SELECT due.id
        FROM app.site_bookings due
        WHERE (
              due.look_at <= clock_timestamp()
              AND (
                  due.status = 'denied'
                  OR greatest(coalesce(due.stay_ends, due.ends_on), due.answered_at::date) > current_date - 60
              )
          ) OR (
              due.look_at IS NULL
              AND due.status = 'opened'
              AND coalesce(due.checked_at, due.opened_at) < clock_timestamp() - CASE
                  WHEN due.opened_at > clock_timestamp() - interval '3 hours' THEN interval '10 minutes'
                  WHEN due.opened_at > clock_timestamp() - interval '3 days' THEN interval '3 hours'
                  ELSE interval '1 day'
              END
          ) OR (
              due.look_at IS NULL
              AND due.status IN ('asked', 'booked')
              AND coalesce(due.stay_starts, due.starts_on) >= current_date - 7
              AND due.checked_at < clock_timestamp() - interval '1 day'
          )
        ORDER BY due.look_at NULLS LAST, coalesce(due.checked_at, due.opened_at)
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.listing_id, s.host_id, s.guest_id, s.status, s.starts_on, s.ends_on, s.reservation_id,
        s.hospitable_reservation_id, s.first_opened_at, s.look_at,
        s.starts_on < current_date - 1 OR s.opened_at < clock_timestamp() - interval '30 days',
        coalesce(s.stay_starts, s.starts_on) >= current_date,
        EXISTS (
            SELECT 1 FROM app.repull_places p
            WHERE p.listing_id = s.listing_id AND p.linked_at <= s.first_opened_at
        )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.match_site_booking(
    target uuid, found_reservation bigint, found_hospitable text, found_total bigint, found_cleaning bigint, itemized boolean, how text, sure boolean, code text, pms_number text,
    made_at timestamptz, found_starts date, found_ends date
)
RETURNS TABLE (new_status text, kept_total bigint, kept_cleaning bigint)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    was text;
    host uuid;
    place uuid;
    total bigint;
    cleaning bigint;
BEGIN
    SELECT s.status, s.host_id, s.listing_id,
           CASE WHEN s.cleaning_cents IS NULL THEN coalesce(found_total, s.total_cents) ELSE s.total_cents END,
           coalesce(s.cleaning_cents, found_cleaning, s.quoted_cleaning_cents, CASE WHEN itemized THEN 0 END)
    INTO was, host, place, total, cleaning
    FROM app.site_bookings s
    WHERE s.id = target
      AND (s.status = 'opened' OR (s.status IN ('asked', 'booked') AND (s.reservation_id = found_reservation OR s.hospitable_reservation_id = found_hospitable)))
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF total IS NULL OR cleaning >= total THEN
        cleaning := NULL;
    END IF;
    RETURN QUERY
    UPDATE app.site_bookings s
    SET status = CASE WHEN was <> 'opened' THEN was WHEN sure THEN 'booked' ELSE 'asked' END,
        reservation_id = found_reservation,
        hospitable_reservation_id = found_hospitable,
        matched_by = CASE WHEN was = 'opened' THEN how ELSE s.matched_by END,
        confirmation_code = coalesce(code, s.confirmation_code),
        pms_reservation_id = coalesce(pms_number, s.pms_reservation_id),
        reserved_at = coalesce(s.reserved_at, made_at),
        stay_starts = found_starts, stay_ends = found_ends,
        booked_at = CASE
            WHEN was = 'opened' AND sure THEN clock_timestamp()
            ELSE s.booked_at
        END,
        total_cents = total,
        cleaning_cents = cleaning
    WHERE s.id = target
    RETURNING s.status, s.total_cents, s.cleaning_cents;
    IF total IS NOT NULL AND cleaning IS NULL
       AND (was = 'booked' OR (was = 'opened' AND sure))
       AND NOT EXISTS (SELECT 1 FROM app.host_fee_charges c WHERE c.booking_id = target) THEN
        INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), a.account_id, place, 'site_booking_cleaning_unknown',
               'site_booking_cleaning_unknown:' || target, true, 'We need a cleaning fee',
               'We could not see the cleaning fee on a booking, so we have not charged the host. Please add it.'
        FROM app.admin_accounts a
        ON CONFLICT DO NOTHING;
    END IF;
    IF was = 'opened' AND NOT sure AND NOT app.account_is_deleted(host) THEN
        INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, title, body)
        VALUES (
            gen_random_uuid(), host, place, 'site_booking_question', 'site_booking_question:' || target,
            'Is this booking from us?',
            'We sent a guest to your booking page, and a booking that looks like theirs came in. '
                || 'Tell us if it is the same guest. We charge no fee before you answer.'
        )
        ON CONFLICT DO NOTHING;
    END IF;
EXCEPTION WHEN unique_violation THEN
    RETURN;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.end_site_booking(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET status = CASE s.status WHEN 'booked' THEN 'cancelled' ELSE 'missed' END,
        cancelled_at = CASE s.status WHEN 'booked' THEN clock_timestamp() END,
        reservation_id = CASE s.status WHEN 'booked' THEN s.reservation_id END,
        hospitable_reservation_id = CASE s.status WHEN 'booked' THEN s.hospitable_reservation_id END,
        total_cents = CASE s.status WHEN 'booked' THEN s.total_cents END,
        cleaning_cents = CASE s.status WHEN 'booked' THEN s.cleaning_cents END,
        look_at = NULL
    WHERE s.id = target AND s.status IN ('opened', 'asked', 'booked')
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.unused_hospitable_reservations(target_listing uuid, candidates text[], codes text[])
RETURNS TABLE (unused text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.id
    FROM unnest(candidates, codes) AS c (id, code)
    WHERE NOT EXISTS (
        SELECT 1 FROM app.site_bookings b
        WHERE b.hospitable_reservation_id = c.id
           OR (b.listing_id = target_listing AND b.reservation_id IS NOT NULL
               AND (b.pms_reservation_id IN (c.id, c.code) OR b.confirmation_code = c.code))
    ) AND NOT EXISTS (
        SELECT 1
        FROM app.repull_sends s
        JOIN app.bookings b ON b.id = s.booking_id
        WHERE b.listing_id = target_listing
          AND (s.pms_reservation_id IN (c.id, c.code) OR s.confirmation_code = c.code)
    )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, bigint, text, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, bigint, text, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.unused_hospitable_reservations(uuid, text[], text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.unused_hospitable_reservations(uuid, text[], text[]) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.unused_hospitable_reservations(uuid, text[], text[]);
DROP FUNCTION app.claim_site_booking();
DROP FUNCTION app.match_site_booking(uuid, bigint, text, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date);

ALTER TABLE app.site_bookings
    DROP CONSTRAINT site_bookings_reservation_kept,
    DROP CONSTRAINT site_bookings_total_needs_reservation;

UPDATE app.site_bookings
SET status = 'missed', booked_at = NULL, cancelled_at = NULL, total_cents = NULL, cleaning_cents = NULL, look_at = NULL
WHERE hospitable_reservation_id IS NOT NULL;

ALTER TABLE app.site_bookings
    DROP COLUMN hospitable_reservation_id,
    ADD CONSTRAINT site_bookings_reservation_kept
        CHECK ((status IN ('asked', 'booked', 'cancelled', 'denied')) = (reservation_id IS NOT NULL)),
    ADD CONSTRAINT site_bookings_check4 CHECK (total_cents IS NULL OR reservation_id IS NOT NULL);

-- +goose StatementBegin
CREATE FUNCTION app.claim_site_booking()
RETURNS TABLE (
    claimed_id uuid, claimed_listing uuid, claimed_host uuid, claimed_guest uuid, claimed_status text,
    claimed_starts date, claimed_ends date, claimed_reservation bigint, sent_at timestamptz,
    held_until timestamptz, last_look boolean, before_stay boolean, watched boolean
)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET checked_at = clock_timestamp(), look_at = clock_timestamp() + interval '15 minutes'
    WHERE s.id = (
        SELECT due.id
        FROM app.site_bookings due
        WHERE (
              due.look_at <= clock_timestamp()
              AND (
                  due.status = 'denied'
                  OR greatest(coalesce(due.stay_ends, due.ends_on), due.answered_at::date) > current_date - 60
              )
          ) OR (
              due.look_at IS NULL
              AND due.status = 'opened'
              AND coalesce(due.checked_at, due.opened_at) < clock_timestamp() - CASE
                  WHEN due.opened_at > clock_timestamp() - interval '3 hours' THEN interval '10 minutes'
                  WHEN due.opened_at > clock_timestamp() - interval '3 days' THEN interval '3 hours'
                  ELSE interval '1 day'
              END
          ) OR (
              due.look_at IS NULL
              AND due.status IN ('asked', 'booked')
              AND coalesce(due.stay_starts, due.starts_on) >= current_date - 7
              AND due.checked_at < clock_timestamp() - interval '1 day'
          )
        ORDER BY due.look_at NULLS LAST, coalesce(due.checked_at, due.opened_at)
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.listing_id, s.host_id, s.guest_id, s.status, s.starts_on, s.ends_on, s.reservation_id,
        s.first_opened_at, s.look_at,
        s.starts_on < current_date - 1 OR s.opened_at < clock_timestamp() - interval '30 days',
        coalesce(s.stay_starts, s.starts_on) >= current_date,
        EXISTS (
            SELECT 1 FROM app.repull_places p
            WHERE p.listing_id = s.listing_id AND p.linked_at <= s.first_opened_at
        )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.match_site_booking(
    target uuid, found_reservation bigint, found_total bigint, found_cleaning bigint, itemized boolean, how text, sure boolean, code text, pms_number text,
    made_at timestamptz, found_starts date, found_ends date
)
RETURNS TABLE (new_status text, kept_total bigint, kept_cleaning bigint)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    was text;
    host uuid;
    place uuid;
    total bigint;
    cleaning bigint;
BEGIN
    SELECT s.status, s.host_id, s.listing_id,
           CASE WHEN s.cleaning_cents IS NULL THEN coalesce(found_total, s.total_cents) ELSE s.total_cents END,
           coalesce(s.cleaning_cents, found_cleaning, s.quoted_cleaning_cents, CASE WHEN itemized THEN 0 END)
    INTO was, host, place, total, cleaning
    FROM app.site_bookings s
    WHERE s.id = target
      AND (s.status = 'opened' OR (s.status IN ('asked', 'booked') AND s.reservation_id = found_reservation))
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    IF total IS NULL OR cleaning >= total THEN
        cleaning := NULL;
    END IF;
    RETURN QUERY
    UPDATE app.site_bookings s
    SET status = CASE WHEN was <> 'opened' THEN was WHEN sure THEN 'booked' ELSE 'asked' END,
        reservation_id = found_reservation,
        matched_by = CASE WHEN was = 'opened' THEN how ELSE s.matched_by END,
        confirmation_code = coalesce(code, s.confirmation_code),
        pms_reservation_id = coalesce(pms_number, s.pms_reservation_id),
        reserved_at = coalesce(s.reserved_at, made_at),
        stay_starts = found_starts, stay_ends = found_ends,
        booked_at = CASE
            WHEN was = 'opened' AND sure THEN clock_timestamp()
            ELSE s.booked_at
        END,
        total_cents = total,
        cleaning_cents = cleaning
    WHERE s.id = target
    RETURNING s.status, s.total_cents, s.cleaning_cents;
    IF total IS NOT NULL AND cleaning IS NULL
       AND (was = 'booked' OR (was = 'opened' AND sure))
       AND NOT EXISTS (SELECT 1 FROM app.host_fee_charges c WHERE c.booking_id = target) THEN
        INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), a.account_id, place, 'site_booking_cleaning_unknown',
               'site_booking_cleaning_unknown:' || target, true, 'We need a cleaning fee',
               'We could not see the cleaning fee on a booking, so we have not charged the host. Please add it.'
        FROM app.admin_accounts a
        ON CONFLICT DO NOTHING;
    END IF;
    IF was = 'opened' AND NOT sure AND NOT app.account_is_deleted(host) THEN
        INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, title, body)
        VALUES (
            gen_random_uuid(), host, place, 'site_booking_question', 'site_booking_question:' || target,
            'Is this booking from us?',
            'We sent a guest to your booking page, and a booking that looks like theirs came in. '
                || 'Tell us if it is the same guest. We charge no fee before you answer.'
        )
        ON CONFLICT DO NOTHING;
    END IF;
EXCEPTION WHEN unique_violation THEN
    RETURN;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.end_site_booking(target uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET status = CASE s.status WHEN 'booked' THEN 'cancelled' ELSE 'missed' END,
        cancelled_at = CASE s.status WHEN 'booked' THEN clock_timestamp() END,
        reservation_id = CASE s.status WHEN 'booked' THEN s.reservation_id END,
        total_cents = CASE s.status WHEN 'booked' THEN s.total_cents END,
        cleaning_cents = CASE s.status WHEN 'booked' THEN s.cleaning_cents END,
        look_at = NULL
    WHERE s.id = target AND s.status IN ('opened', 'asked', 'booked')
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) TO __APP_ROLE__;
