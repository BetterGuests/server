-- +goose Up

ALTER TABLE app.site_bookings
    DROP CONSTRAINT site_bookings_status_check,
    DROP CONSTRAINT site_bookings_check1,
    DROP CONSTRAINT site_bookings_check2,
    ADD COLUMN first_opened_at timestamptz,
    ADD COLUMN look_at timestamptz,
    ADD COLUMN matched_by text CHECK (matched_by IN ('email', 'name')),
    ADD COLUMN confirmation_code text CHECK (length(confirmation_code) BETWEEN 1 AND 255),
    ADD COLUMN pms_reservation_id text CHECK (length(pms_reservation_id) BETWEEN 1 AND 255),
    ADD COLUMN reserved_at timestamptz,
    ADD COLUMN stay_starts date,
    ADD COLUMN stay_ends date,
    ADD COLUMN answered_at timestamptz,
    ADD COLUMN disputed_at timestamptz,
    ADD COLUMN dispute_reason text CHECK (length(dispute_reason) BETWEEN 1 AND 1000),
    ADD COLUMN dispute_settled_at timestamptz,
    ADD COLUMN dispute_settled_by uuid REFERENCES app.accounts (id);

UPDATE app.site_bookings SET first_opened_at = opened_at;

ALTER TABLE app.site_bookings
    ALTER COLUMN first_opened_at SET DEFAULT now(),
    ALTER COLUMN first_opened_at SET NOT NULL,
    ADD CONSTRAINT site_bookings_status_check
        CHECK (status IN ('opened', 'asked', 'booked', 'cancelled', 'denied', 'missed')),
    ADD CONSTRAINT site_bookings_reservation_kept
        CHECK ((status IN ('asked', 'booked', 'cancelled', 'denied')) = (reservation_id IS NOT NULL)),
    ADD CONSTRAINT site_bookings_booked_when
        CHECK (CASE WHEN status IN ('booked', 'cancelled') THEN booked_at IS NOT NULL
                    WHEN status = 'denied' THEN true
                    ELSE booked_at IS NULL END),
    ADD CONSTRAINT site_bookings_stay_dates
        CHECK ((stay_starts IS NULL) = (stay_ends IS NULL) AND (stay_ends IS NULL OR stay_ends > stay_starts)),
    ADD CONSTRAINT site_bookings_dispute_has_reason
        CHECK ((disputed_at IS NULL) = (dispute_reason IS NULL)),
    ADD CONSTRAINT site_bookings_settled_dispute
        CHECK ((dispute_settled_at IS NULL) = (dispute_settled_by IS NULL)
               AND (dispute_settled_at IS NULL OR disputed_at IS NOT NULL));

DROP INDEX app.site_bookings_one_open_idx;
CREATE UNIQUE INDEX site_bookings_one_open_idx
    ON app.site_bookings (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'asked', 'booked');
DROP INDEX app.site_bookings_check_idx;
CREATE INDEX site_bookings_check_idx
    ON app.site_bookings ((coalesce(checked_at, opened_at))) WHERE status IN ('opened', 'asked', 'booked');
CREATE INDEX site_bookings_look_idx ON app.site_bookings (look_at) WHERE look_at IS NOT NULL;
CREATE INDEX site_bookings_dispute_idx
    ON app.site_bookings (disputed_at) WHERE disputed_at IS NOT NULL AND dispute_settled_at IS NULL;
CREATE INDEX site_bookings_settled_by_idx ON app.site_bookings (dispute_settled_by);

ALTER TABLE app.repull_sends
    ADD COLUMN confirmation_code text CHECK (length(confirmation_code) BETWEEN 1 AND 255),
    ADD COLUMN pms_reservation_id text CHECK (length(pms_reservation_id) BETWEEN 1 AND 255);

-- +goose StatementBegin
CREATE FUNCTION app.forget_old_repull_numbers()
RETURNS trigger
LANGUAGE plpgsql
VOLATILE
SET search_path = pg_catalog
AS $$
BEGIN
    NEW.confirmation_code := NULL;
    NEW.pms_reservation_id := NULL;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.forget_old_repull_numbers() FROM PUBLIC;

CREATE TRIGGER repull_sends_forget_old_numbers
    BEFORE UPDATE OF reservation_id ON app.repull_sends
    FOR EACH ROW WHEN (OLD.reservation_id IS DISTINCT FROM NEW.reservation_id)
    EXECUTE FUNCTION app.forget_old_repull_numbers();

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.open_site_booking(target_listing uuid, stay_starts date, stay_ends date)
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

DROP FUNCTION app.claim_site_booking();
DROP FUNCTION app.record_site_booking(uuid, bigint, bigint);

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
CREATE FUNCTION app.finish_site_look(target uuid, held timestamptz)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s SET look_at = NULL WHERE s.id = target AND s.look_at = held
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
CREATE FUNCTION app.ask_site_booking_looks(about_place bigint, about_reservation bigint, about_check_in date)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.site_bookings s
    SET look_at = clock_timestamp()
    FROM app.repull_places p
    WHERE p.place_id = about_place AND s.listing_id = p.listing_id
      AND (
          (s.status IN ('asked', 'booked') AND s.reservation_id = about_reservation)
          OR (
              s.status = 'opened'
              AND (about_check_in IS NULL OR about_check_in BETWEEN s.starts_on - 14 AND s.starts_on + 14)
          )
      )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.answer_site_booking(target uuid, ours boolean)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.site_bookings s
    SET status = CASE WHEN ours THEN 'booked' ELSE 'denied' END,
        booked_at = CASE WHEN ours THEN clock_timestamp() END,
        look_at = CASE WHEN ours THEN clock_timestamp() END,
        answered_at = clock_timestamp()
    WHERE s.id = target AND s.host_id = app.current_user_id() AND s.status = 'asked';
    RETURN FOUND;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.dispute_site_booking(target uuid, reason text)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    place uuid;
BEGIN
    UPDATE app.site_bookings s
    SET disputed_at = clock_timestamp(), dispute_reason = reason
    WHERE s.id = target AND s.host_id = app.current_user_id()
      AND s.status = 'booked' AND s.disputed_at IS NULL
    RETURNING s.listing_id INTO place;
    IF NOT FOUND THEN
        RETURN false;
    END IF;
    INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, for_team, title, body)
    SELECT gen_random_uuid(), a.account_id, place, 'site_booking_disputed', 'site_booking_disputed:' || target, true,
           'A host says a booking is not ours', 'A host disputes our fee for a booking on their own site. Please decide.'
    FROM app.admin_accounts a
    ON CONFLICT DO NOTHING;
    RETURN true;
END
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
CREATE FUNCTION app.settle_site_booking_dispute(target uuid, refund boolean)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.site_bookings s
    SET status = CASE WHEN refund THEN 'denied' ELSE s.status END,
        look_at = CASE WHEN refund THEN clock_timestamp() ELSE s.look_at END,
        dispute_settled_at = clock_timestamp(), dispute_settled_by = app.current_user_id()
    WHERE s.id = target AND app.is_admin() AND s.host_id <> app.current_user_id()
      AND s.status = 'booked' AND s.disputed_at IS NOT NULL AND s.dispute_settled_at IS NULL;
    RETURN FOUND;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.unused_repull_reservations(candidates bigint[])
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
    ) AND NOT EXISTS (
        SELECT 1 FROM app.site_bookings b WHERE b.reservation_id = c.id
    )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.save_repull_numbers(target_booking uuid, of_reservation bigint, code text, pms_number text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.repull_sends s
    SET confirmation_code = coalesce(code, s.confirmation_code),
        pms_reservation_id = coalesce(pms_number, s.pms_reservation_id)
    WHERE s.booking_id = target_booking AND s.reservation_id = of_reservation
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.repull_booking_pays_here(target_booking uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.pays_here FROM app.bookings b WHERE b.id = target_booking
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.sent_bookings_of_host(most integer)
RETURNS TABLE (
    sent_booking uuid, sent_listing uuid, listing_title text, stay_from date, stay_to date, booking_status text,
    code text, pms_number text, sent_on timestamptz, fee bigint, fee_state text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, l.id, l.title, b.starts_on, b.ends_on, b.status, s.confirmation_code, s.pms_reservation_id,
           s.sent_at, c.amount_cents::bigint, c.status
    FROM app.repull_sends s
    JOIN app.bookings b ON b.id = s.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.host_fee_charges c ON c.booking_id = b.id
    WHERE l.host_id = app.current_user_id() AND s.reservation_id IS NOT NULL
      AND b.status IN ('confirmed', 'completed', 'cancelled')
    ORDER BY s.sent_at DESC
    LIMIT least(greatest(most, 1), 200)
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

REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.finish_site_look(uuid, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.finish_site_look(uuid, timestamptz) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.ask_site_booking_looks(bigint, bigint, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.ask_site_booking_looks(bigint, bigint, date) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.answer_site_booking(uuid, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.answer_site_booking(uuid, boolean) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.dispute_site_booking(uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.dispute_site_booking(uuid, text) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.site_booking_disputes(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.site_booking_disputes(integer) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.settle_site_booking_dispute(uuid, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.settle_site_booking_dispute(uuid, boolean) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.save_repull_numbers(uuid, bigint, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.save_repull_numbers(uuid, bigint, text, text) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.repull_booking_pays_here(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.repull_booking_pays_here(uuid) TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.sent_bookings_of_host(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.sent_bookings_of_host(integer) TO __APP_ROLE__;

-- +goose Down

DELETE FROM app.notifications WHERE kind IN ('site_booking_question', 'site_booking_disputed');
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
                     'refund_failed', 'refund_outside_app')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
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
                         'payout_sent', 'payout_setup_needed', 'payout_on_hold', 'cashback_paid', 'cashback_earned')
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

DROP FUNCTION app.finish_site_look(uuid, timestamptz);
DROP FUNCTION app.match_site_booking(uuid, bigint, bigint, text, boolean, text, text, timestamptz, date, date);
DROP FUNCTION app.ask_site_booking_looks(bigint, bigint, date);
DROP FUNCTION app.answer_site_booking(uuid, boolean);
DROP FUNCTION app.dispute_site_booking(uuid, text);
DROP FUNCTION app.site_booking_disputes(integer);
DROP FUNCTION app.settle_site_booking_dispute(uuid, boolean);
DROP FUNCTION app.save_repull_numbers(uuid, bigint, text, text);
DROP FUNCTION app.repull_booking_pays_here(uuid);
DROP FUNCTION app.sent_bookings_of_host(integer);
DROP FUNCTION app.claim_site_booking();
DROP TRIGGER repull_sends_forget_old_numbers ON app.repull_sends;
DROP FUNCTION app.forget_old_repull_numbers();
ALTER TABLE app.repull_sends DROP COLUMN confirmation_code, DROP COLUMN pms_reservation_id;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.unused_repull_reservations(candidates bigint[])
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

DROP INDEX app.site_bookings_one_open_idx;
DROP INDEX app.site_bookings_check_idx;
DROP INDEX app.site_bookings_look_idx;
DROP INDEX app.site_bookings_dispute_idx;
ALTER TABLE app.site_bookings
    DROP CONSTRAINT site_bookings_status_check,
    DROP CONSTRAINT site_bookings_reservation_kept,
    DROP CONSTRAINT site_bookings_booked_when;
UPDATE app.site_bookings
SET status = 'missed', reservation_id = NULL, total_cents = NULL, booked_at = NULL
WHERE status IN ('asked', 'denied');
ALTER TABLE app.site_bookings
    ADD CONSTRAINT site_bookings_status_check CHECK (status IN ('opened', 'booked', 'cancelled', 'missed')),
    ADD CONSTRAINT site_bookings_check1
        CHECK ((status IN ('booked', 'cancelled')) = (reservation_id IS NOT NULL)),
    ADD CONSTRAINT site_bookings_check2 CHECK ((status IN ('booked', 'cancelled')) = (booked_at IS NOT NULL)),
    DROP COLUMN first_opened_at,
    DROP COLUMN look_at,
    DROP COLUMN matched_by,
    DROP COLUMN confirmation_code,
    DROP COLUMN pms_reservation_id,
    DROP COLUMN reserved_at,
    DROP COLUMN stay_starts,
    DROP COLUMN stay_ends,
    DROP COLUMN answered_at,
    DROP COLUMN disputed_at,
    DROP COLUMN dispute_reason,
    DROP COLUMN dispute_settled_at,
    DROP COLUMN dispute_settled_by;
CREATE UNIQUE INDEX site_bookings_one_open_idx
    ON app.site_bookings (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'booked');
CREATE INDEX site_bookings_check_idx
    ON app.site_bookings ((coalesce(checked_at, opened_at))) WHERE status IN ('opened', 'booked');

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.open_site_booking(target_listing uuid, stay_starts date, stay_ends date)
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
CREATE OR REPLACE FUNCTION app.end_site_booking(target uuid)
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

REVOKE ALL ON FUNCTION app.claim_site_booking() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_site_booking() TO __APP_ROLE__;
REVOKE ALL ON FUNCTION app.record_site_booking(uuid, bigint, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_site_booking(uuid, bigint, bigint) TO __APP_ROLE__;
