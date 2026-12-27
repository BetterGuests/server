-- +goose Up

DROP TRIGGER bookings_wait_for_repull ON app.bookings;
DROP TRIGGER repull_sends_forget_old_numbers ON app.repull_sends;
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
DROP FUNCTION app.unused_repull_reservations(bigint[]);
DROP FUNCTION app.forget_old_repull_numbers();
DROP FUNCTION app.save_repull_numbers(uuid, bigint, text, text);
DROP FUNCTION app.repull_booking_pays_here(uuid);
DROP FUNCTION app.ask_site_booking_looks(bigint, bigint, date);
DROP POLICY bookings_dates_taken ON app.bookings;
DROP POLICY booking_cancellations_dates_taken ON app.booking_cancellations;

ALTER TABLE app.listing_calendar_blocks NO FORCE ROW LEVEL SECURITY;
UPDATE app.listing_calendar_blocks SET repull_place_id = NULL WHERE repull_place_id IS NOT NULL;
ALTER TABLE app.listing_calendar_blocks FORCE ROW LEVEL SECURITY;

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
        WHERE c.feed_id IS NULL
    ) held
      ON held.listing_id = k.listing_id
     AND held.ends_on >= earliest_checkout
    WHERE k.token = link_token
    ORDER BY held.starts_on
    LIMIT 1000
$$;
-- +goose StatementEnd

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
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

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

DROP FUNCTION app.claim_site_booking();
DROP FUNCTION app.match_site_booking(uuid, bigint, text, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date);

-- +goose StatementBegin
CREATE FUNCTION app.claim_site_booking()
RETURNS TABLE (
    claimed_id uuid, claimed_listing uuid, claimed_host uuid, claimed_guest uuid, claimed_status text,
    claimed_starts date, claimed_ends date, claimed_reservation text, sent_at timestamptz,
    held_until timestamptz, last_look boolean, before_stay boolean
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
        WHERE (due.status IN ('opened', 'denied') OR due.hospitable_reservation_id IS NOT NULL)
          AND ((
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
          ))
        ORDER BY due.look_at NULLS LAST, coalesce(due.checked_at, due.opened_at)
        LIMIT 1
        FOR UPDATE SKIP LOCKED
    )
    RETURNING s.id, s.listing_id, s.host_id, s.guest_id, s.status, s.starts_on, s.ends_on,
        s.hospitable_reservation_id, s.first_opened_at, s.look_at,
        s.starts_on < current_date - 1 OR s.opened_at < clock_timestamp() - interval '30 days',
        coalesce(s.stay_starts, s.starts_on) >= current_date
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.match_site_booking(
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

REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, text, bigint, bigint, boolean, text, boolean, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, text, bigint, bigint, boolean, text, boolean, text, timestamptz, date, date) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
DO $$
BEGIN
    RAISE EXCEPTION 'Repull was removed, so this step cannot be undone';
END
$$;
-- +goose StatementEnd
