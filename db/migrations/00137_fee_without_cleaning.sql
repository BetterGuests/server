-- +goose Up

ALTER TABLE app.site_bookings
    ADD COLUMN quoted_cleaning_cents bigint CHECK (quoted_cleaning_cents >= 0),
    ADD COLUMN cleaning_cents bigint,
    ADD COLUMN cleaning_set_by uuid REFERENCES app.accounts (id),
    ADD CONSTRAINT site_bookings_cleaning_inside_total
        CHECK (cleaning_cents IS NULL OR (total_cents IS NOT NULL AND cleaning_cents >= 0 AND cleaning_cents < total_cents));

CREATE INDEX site_bookings_cleaning_set_by_idx ON app.site_bookings (cleaning_set_by);
CREATE INDEX site_bookings_without_cleaning_idx
    ON app.site_bookings (booked_at) WHERE status = 'booked' AND total_cents IS NOT NULL AND cleaning_cents IS NULL;

DROP FUNCTION app.open_site_booking(uuid, date, date);
DROP FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date);
DROP FUNCTION app.site_booking_disputes(integer);

-- +goose StatementBegin
CREATE FUNCTION app.open_site_booking(target_listing uuid, stay_starts date, stay_ends date, quoted_cleaning bigint)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.site_bookings AS s (listing_id, host_id, guest_id, starts_on, ends_on, quoted_cleaning_cents)
    SELECT l.id, l.host_id, app.current_user_id(), stay_starts, stay_ends, quoted_cleaning
    FROM app.listings l
    WHERE l.id = target_listing AND l.host_id <> app.current_user_id()
    ON CONFLICT (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'asked', 'booked')
    DO UPDATE SET opened_at = now(),
        quoted_cleaning_cents = coalesce(quoted_cleaning, s.quoted_cleaning_cents)
    WHERE s.status = 'opened'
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

-- +goose StatementBegin
CREATE FUNCTION app.site_booking_disputes(most integer)
RETURNS TABLE (
    dispute_id uuid, dispute_listing uuid, listing_title text, stay_from date, stay_to date,
    sent_at timestamptz, made_at timestamptz, how text, host_agreed boolean, code text, pms_number text,
    stay_total bigint, stay_cleaning bigint, fee bigint, asked_at timestamptz, reason text, own boolean
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT s.id, s.listing_id, l.title, coalesce(s.stay_starts, s.starts_on), coalesce(s.stay_ends, s.ends_on),
           s.first_opened_at, s.reserved_at, s.matched_by, s.answered_at IS NOT NULL, s.confirmation_code,
           s.pms_reservation_id, s.total_cents, s.cleaning_cents,
           c.amount_cents::bigint, s.disputed_at, s.dispute_reason, s.host_id = app.current_user_id()
    FROM app.site_bookings s
    JOIN app.listings l ON l.id = s.listing_id
    LEFT JOIN app.host_fee_charges c ON c.booking_id = s.id
    WHERE app.is_admin() AND s.status = 'booked' AND s.disputed_at IS NOT NULL AND s.dispute_settled_at IS NULL
    ORDER BY s.disputed_at
    LIMIT least(greatest(most, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.site_bookings_without_cleaning(most integer)
RETURNS TABLE (
    unclear_id uuid, unclear_listing uuid, listing_title text, stay_from date, stay_to date,
    code text, pms_number text, stay_total bigint, own boolean
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT s.id, s.listing_id, l.title, coalesce(s.stay_starts, s.starts_on), coalesce(s.stay_ends, s.ends_on),
           s.confirmation_code, s.pms_reservation_id, s.total_cents, s.host_id = app.current_user_id()
    FROM app.site_bookings s
    JOIN app.listings l ON l.id = s.listing_id
    WHERE app.is_admin() AND s.status = 'booked' AND s.total_cents IS NOT NULL AND s.cleaning_cents IS NULL
      AND NOT EXISTS (SELECT 1 FROM app.host_fee_charges c WHERE c.booking_id = s.id)
    ORDER BY s.booked_at
    LIMIT least(greatest(most, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.set_site_booking_cleaning(target uuid, cleaning bigint)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.site_bookings s
    SET cleaning_cents = cleaning, cleaning_set_by = app.current_user_id(), look_at = clock_timestamp()
    WHERE s.id = target AND app.is_admin() AND s.host_id <> app.current_user_id()
      AND s.status = 'booked' AND s.cleaning_cents IS NULL AND cleaning >= 0 AND cleaning < s.total_cents
      AND NOT EXISTS (SELECT 1 FROM app.host_fee_charges c WHERE c.booking_id = s.id);
    RETURN FOUND;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.notifications_awaiting_email(batch_size integer)
RETURNS TABLE (
    notification_id uuid,
    account_id uuid,
    booking_id uuid,
    kind text,
    title text,
    body text,
    for_team boolean,
    team_email text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT n.id, n.account_id, n.booking_id, n.kind, n.title, n.body, n.for_team,
           CASE WHEN n.for_team THEN a.email END
    FROM app.notifications n
    LEFT JOIN app.admin_accounts a ON a.account_id = n.account_id
    WHERE n.emailed_at IS NULL
      AND n.email_attempts < 5
      AND n.created_at > now() - interval '3 days'
      AND n.kind IN ('report_filed', 'report_received', 'problem_reported', 'problem_resolved',
                     'listing_paused', 'listing_unpaused',
                     'id_expiring', 'identity_in_review', 'identity_review',
                     'native_id_review', 'native_id_result',
                     'user_report_filed', 'payment_disputed',
                     'refund_failed', 'refund_outside_app', 'site_booking_disputed', 'site_booking_cleaning_unknown')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.open_site_booking(uuid, date, date, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_site_booking(uuid, date, date, bigint) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.site_booking_disputes(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.site_booking_disputes(integer) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.site_bookings_without_cleaning(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.site_bookings_without_cleaning(integer) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.set_site_booking_cleaning(uuid, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.set_site_booking_cleaning(uuid, bigint) TO __APP_ROLE__;

-- +goose Down

DELETE FROM app.notifications WHERE kind = 'site_booking_cleaning_unknown';
DROP FUNCTION app.open_site_booking(uuid, date, date, bigint);
DROP FUNCTION app.match_site_booking(uuid, bigint, bigint, bigint, boolean, text, boolean, text, text, timestamptz, date, date);
DROP FUNCTION app.site_booking_disputes(integer);
DROP FUNCTION app.site_bookings_without_cleaning(integer);
DROP FUNCTION app.set_site_booking_cleaning(uuid, bigint);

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
    ON CONFLICT (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'asked', 'booked')
    DO UPDATE SET opened_at = now()
    WHERE s.status = 'opened'
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.match_site_booking(
    target uuid, found_reservation bigint, found_total bigint, how text, sure boolean, code text, pms_number text,
    made_at timestamptz, found_starts date, found_ends date
)
RETURNS TABLE (new_status text, kept_total bigint)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    was text;
    host uuid;
    place uuid;
BEGIN
    SELECT s.status, s.host_id, s.listing_id INTO was, host, place
    FROM app.site_bookings s
    WHERE s.id = target
      AND (s.status = 'opened' OR (s.status IN ('asked', 'booked') AND s.reservation_id = found_reservation))
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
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
        total_cents = coalesce(s.total_cents, found_total)
    WHERE s.id = target
    RETURNING s.status, s.total_cents;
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
        look_at = NULL
    WHERE s.id = target AND s.status IN ('opened', 'asked', 'booked')
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.site_booking_disputes(most integer)
RETURNS TABLE (
    dispute_id uuid, dispute_listing uuid, listing_title text, stay_from date, stay_to date,
    sent_at timestamptz, made_at timestamptz, how text, host_agreed boolean, code text, pms_number text,
    stay_total bigint, asked_at timestamptz, reason text, own boolean
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT s.id, s.listing_id, l.title, coalesce(s.stay_starts, s.starts_on), coalesce(s.stay_ends, s.ends_on),
           s.first_opened_at, s.reserved_at, s.matched_by, s.answered_at IS NOT NULL, s.confirmation_code,
           s.pms_reservation_id, s.total_cents, s.disputed_at, s.dispute_reason, s.host_id = app.current_user_id()
    FROM app.site_bookings s
    JOIN app.listings l ON l.id = s.listing_id
    WHERE app.is_admin() AND s.status = 'booked' AND s.disputed_at IS NOT NULL AND s.dispute_settled_at IS NULL
    ORDER BY s.disputed_at
    LIMIT least(greatest(most, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.notifications_awaiting_email(batch_size integer)
RETURNS TABLE (
    notification_id uuid,
    account_id uuid,
    booking_id uuid,
    kind text,
    title text,
    body text,
    for_team boolean,
    team_email text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT n.id, n.account_id, n.booking_id, n.kind, n.title, n.body, n.for_team,
           CASE WHEN n.for_team THEN a.email END
    FROM app.notifications n
    LEFT JOIN app.admin_accounts a ON a.account_id = n.account_id
    WHERE n.emailed_at IS NULL
      AND n.email_attempts < 5
      AND n.created_at > now() - interval '3 days'
      AND n.kind IN ('report_filed', 'report_received', 'problem_reported', 'problem_resolved',
                     'listing_paused', 'listing_unpaused',
                     'id_expiring', 'identity_in_review', 'identity_review',
                     'native_id_review', 'native_id_result',
                     'user_report_filed', 'payment_disputed',
                     'refund_failed', 'refund_outside_app', 'site_booking_disputed')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.open_site_booking(uuid, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_site_booking(uuid, date, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.site_booking_disputes(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.site_booking_disputes(integer) TO __APP_ROLE__;

ALTER TABLE app.site_bookings
    DROP CONSTRAINT site_bookings_cleaning_inside_total,
    DROP COLUMN quoted_cleaning_cents,
    DROP COLUMN cleaning_cents,
    DROP COLUMN cleaning_set_by;
