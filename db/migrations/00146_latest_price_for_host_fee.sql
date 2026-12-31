-- +goose Up

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.match_site_booking(
    target uuid, found_reservation text, found_total bigint, found_cleaning bigint, itemized boolean, how text, sure boolean, code text,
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
    charged boolean := EXISTS (SELECT 1 FROM app.host_fee_charges c WHERE c.booking_id = target);
BEGIN
    SELECT s.status, s.host_id, s.listing_id,
           CASE WHEN charged THEN s.total_cents ELSE coalesce(found_total, s.total_cents) END,
           coalesce(
               CASE WHEN charged OR s.cleaning_set_by IS NOT NULL THEN s.cleaning_cents END,
               found_cleaning, s.cleaning_cents, s.quoted_cleaning_cents, CASE WHEN itemized THEN 0 END
           )
    INTO was, host, place, total, cleaning
    FROM app.site_bookings s
    WHERE s.id = target
      AND (s.status = 'opened' OR (s.status IN ('asked', 'booked') AND s.hospitable_reservation_id = found_reservation))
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
        hospitable_reservation_id = found_reservation,
        matched_by = CASE WHEN was = 'opened' THEN how ELSE s.matched_by END,
        confirmation_code = coalesce(code, s.confirmation_code),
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
       AND NOT charged THEN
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

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.match_site_booking(
    target uuid, found_reservation text, found_total bigint, found_cleaning bigint, itemized boolean, how text, sure boolean, code text,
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
      AND (s.status = 'opened' OR (s.status IN ('asked', 'booked') AND s.hospitable_reservation_id = found_reservation))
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
        hospitable_reservation_id = found_reservation,
        matched_by = CASE WHEN was = 'opened' THEN how ELSE s.matched_by END,
        confirmation_code = coalesce(code, s.confirmation_code),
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
