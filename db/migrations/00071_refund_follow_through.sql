-- +goose Up

ALTER TABLE app.booking_settlements
    ADD COLUMN refund_status text NOT NULL DEFAULT 'pending'
        CONSTRAINT booking_settlements_refund_status_check
        CHECK (refund_status IN ('pending', 'succeeded', 'failed', 'returned')),
    ADD COLUMN refund_checked_at timestamptz;

UPDATE app.booking_settlements SET refund_status = 'succeeded' WHERE stripe_refund_id IS NOT NULL;

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_refund_status_check,
    ADD CONSTRAINT booking_cancellations_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed', 'returned')),
    ADD COLUMN refund_checked_at timestamptz;

ALTER TABLE app.stay_reports
    DROP CONSTRAINT stay_reports_refund_status_check,
    ADD CONSTRAINT stay_reports_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed', 'returned')),
    ADD COLUMN refund_checked_at timestamptz;

CREATE TABLE app.failed_refunds (
    id                uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    stripe_refund_id  text NOT NULL UNIQUE CHECK (length(stripe_refund_id) BETWEEN 1 AND 200),
    booking_id        uuid NOT NULL REFERENCES app.bookings(id),
    source            text NOT NULL CHECK (source IN ('', 'cancellation', 'report', 'settlement')),
    amount_cents      integer NOT NULL CHECK (amount_cents >= 0),
    failed_at         timestamptz NOT NULL DEFAULT now(),
    resolved_at       timestamptz,
    resolved_by       uuid REFERENCES app.accounts(id),
    resolution_note   text CHECK (resolution_note IS NULL OR length(resolution_note) BETWEEN 1 AND 500),
    CHECK ((resolved_at IS NULL) = (resolved_by IS NULL AND resolution_note IS NULL))
);

CREATE INDEX failed_refunds_booking_id_idx ON app.failed_refunds (booking_id);
CREATE INDEX failed_refunds_resolved_by_idx ON app.failed_refunds (resolved_by);

ALTER TABLE app.failed_refunds ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.failed_refunds FORCE ROW LEVEL SECURITY;

CREATE POLICY failed_refunds_team_select ON app.failed_refunds
    FOR SELECT TO __APP_ROLE__
    USING (app.is_admin());

GRANT SELECT ON app.failed_refunds TO __APP_ROLE__;

CREATE POLICY failed_refunds_migrator_select ON app.failed_refunds
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY failed_refunds_migrator_insert ON app.failed_refunds
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (true);

CREATE POLICY failed_refunds_migrator_update ON app.failed_refunds
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY booking_settlements_refund_event_update ON app.booking_settlements
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.record_refund_event(
    refund_id text,
    intent_id text,
    new_status text,
    refund_cents integer,
    refund_source text
)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    paid record;
    failed boolean := new_status IN ('failed', 'canceled');
    alert_kind text;
    alert_title text;
    alert_body text;
BEGIN
    SELECT p.booking_id, p.status, l.title INTO paid
    FROM app.payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE p.stripe_payment_intent_id = intent_id;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    IF new_status = 'succeeded' AND refund_source = 'cancellation' THEN
        UPDATE app.booking_cancellations c
        SET refund_status = 'succeeded', stripe_refund_id = refund_id
        WHERE c.booking_id = paid.booking_id AND c.refund_status = 'pending';
    ELSIF new_status = 'succeeded' AND refund_source = 'report' THEN
        UPDATE app.stay_reports r
        SET refund_status = 'succeeded', stripe_refund_id = refund_id
        WHERE r.booking_id = paid.booking_id AND r.refund_status = 'pending';
    ELSIF failed AND refund_source = 'cancellation' THEN
        UPDATE app.booking_cancellations c
        SET refund_status = 'failed', stripe_refund_id = refund_id
        WHERE c.booking_id = paid.booking_id AND c.refund_status IN ('pending', 'succeeded')
          AND (c.stripe_refund_id IS NULL OR c.stripe_refund_id = refund_id);
    ELSIF failed AND refund_source = 'report' THEN
        UPDATE app.stay_reports r
        SET refund_status = 'failed', stripe_refund_id = refund_id
        WHERE r.booking_id = paid.booking_id AND r.refund_status IN ('pending', 'succeeded')
          AND (r.stripe_refund_id IS NULL OR r.stripe_refund_id = refund_id);
    ELSIF new_status = 'succeeded' AND refund_source = 'settlement' THEN
        UPDATE app.booking_settlements s
        SET refund_status = 'succeeded', updated_at = now()
        WHERE s.booking_id = paid.booking_id AND s.refund_status = 'pending'
          AND (s.stripe_refund_id IS NULL OR s.stripe_refund_id = refund_id);
    ELSIF failed AND refund_source = 'settlement' THEN
        UPDATE app.booking_settlements s
        SET refund_status = 'failed', updated_at = now()
        WHERE s.booking_id = paid.booking_id AND s.refund_status IN ('pending', 'succeeded')
          AND (s.stripe_refund_id IS NULL OR s.stripe_refund_id = refund_id);
    END IF;

    IF failed THEN
        INSERT INTO app.failed_refunds (stripe_refund_id, booking_id, source, amount_cents)
        VALUES (refund_id, paid.booking_id, refund_source, refund_cents)
        ON CONFLICT (stripe_refund_id) DO NOTHING;
    END IF;

    IF failed THEN
        alert_kind := 'refund_failed';
        alert_title := 'A refund failed';
        alert_body := 'A refund of ' || app.format_cents(refund_cents) || ' for ' || paid.title
            || ' did not reach the guest. Send the money another way, then record it under Payouts.';
    ELSIF refund_source = '' AND paid.status = 'succeeded' THEN
        alert_kind := 'refund_outside_app';
        alert_title := 'A refund was made outside the app';
        alert_body := app.format_cents(refund_cents) || ' was refunded for ' || paid.title
            || ' in Stripe. Check whether the host payout needs to change.';
    ELSE
        RETURN true;
    END IF;

    INSERT INTO app.notifications (id, account_id, booking_id, kind, event_key, for_team, title, body)
    SELECT gen_random_uuid(), a.account_id, paid.booking_id, alert_kind, alert_kind || ':' || refund_id, true,
           alert_title, left(alert_body, 500)
    FROM app.admin_accounts a
    JOIN app.accounts known ON known.id = a.account_id
    ON CONFLICT DO NOTHING;

    RETURN true;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.refunds_to_check(batch_size integer)
RETURNS TABLE (refund_id text, payment_intent_id text, source text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH sent AS (
        SELECT c.stripe_refund_id, c.payment_intent_id, 'cancellation' AS source, c.refund_status, c.refund_checked_at, c.created_at
        FROM app.booking_cancellations c
        UNION ALL
        SELECT r.stripe_refund_id, r.payment_intent_id, 'report', r.refund_status, r.refund_checked_at, coalesce(r.resolved_at, r.created_at)
        FROM app.stay_reports r
        UNION ALL
        SELECT s.stripe_refund_id, p.stripe_payment_intent_id, 'settlement', s.refund_status, s.refund_checked_at, s.created_at
        FROM app.booking_settlements s
        JOIN app.payments p ON p.booking_id = s.booking_id
    )
    SELECT t.stripe_refund_id, t.payment_intent_id, t.source
    FROM sent t
    WHERE t.stripe_refund_id IS NOT NULL AND t.refund_status IN ('pending', 'succeeded')
      AND (
        t.refund_checked_at IS NULL
        OR (t.refund_status = 'pending' AND t.refund_checked_at < now() - interval '5 minutes')
        OR (t.created_at > now() - interval '30 days' AND t.refund_checked_at < now() - interval '1 day')
      )
    ORDER BY t.refund_checked_at NULLS FIRST, t.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_refund_checked(target_refund text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.booking_cancellations c SET refund_checked_at = now() WHERE c.stripe_refund_id = target_refund;
    UPDATE app.stay_reports r SET refund_checked_at = now() WHERE r.stripe_refund_id = target_refund;
    UPDATE app.booking_settlements s SET refund_checked_at = now() WHERE s.stripe_refund_id = target_refund;
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.settlement_refund_returned(target_booking uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.booking_settlements s
        WHERE s.booking_id = target_booking AND s.refund_status = 'returned'
    )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.team_failed_refunds(batch_size integer)
RETURNS TABLE (
    refund_id text,
    listing_title text,
    guest_name text,
    amount_cents integer,
    currency text,
    failed_at timestamptz,
    can_resolve boolean
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT f.stripe_refund_id, l.title, coalesce(n.display_name, ''), f.amount_cents, p.currency, f.failed_at,
           app.current_user_id() NOT IN (p.host_id, p.guest_id)
    FROM app.failed_refunds f
    JOIN app.bookings b ON b.id = f.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    JOIN app.payments p ON p.booking_id = f.booking_id
    LEFT JOIN app.account_names n ON n.account_id = p.guest_id
    WHERE app.is_admin() AND f.resolved_at IS NULL
    ORDER BY f.failed_at, f.stripe_refund_id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.resolve_failed_refund(target_refund text, note text)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    returned record;
BEGIN
    UPDATE app.failed_refunds f
    SET resolved_at = now(), resolved_by = app.current_user_id(), resolution_note = note
    FROM app.payments p
    WHERE f.stripe_refund_id = target_refund AND f.resolved_at IS NULL
      AND p.booking_id = f.booking_id
      AND app.is_admin()
      AND app.current_user_id() NOT IN (p.host_id, p.guest_id)
    RETURNING f.booking_id, f.source INTO returned;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    UPDATE app.booking_cancellations c SET refund_status = 'returned'
    WHERE returned.source = 'cancellation' AND c.booking_id = returned.booking_id AND c.refund_status = 'failed';
    UPDATE app.stay_reports r SET refund_status = 'returned'
    WHERE returned.source = 'report' AND r.booking_id = returned.booking_id AND r.refund_status = 'failed';
    UPDATE app.booking_settlements s
    SET refund_status = 'returned', stripe_refund_id = coalesce(s.stripe_refund_id, target_refund)
    WHERE returned.source = 'settlement' AND s.booking_id = returned.booking_id AND s.refund_status = 'failed';
    RETURN true;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.queue_team_alerts()
RETURNS TABLE (account_id uuid, booking_id uuid, kind text, title text, body text, for_team boolean)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
BEGIN

    INSERT INTO app.accounts (id)
    SELECT a.account_id FROM app.admin_accounts a
    ON CONFLICT (id) DO NOTHING;

    RETURN QUERY
    WITH wanted AS (
        SELECT a.account_id AS recipient, r.booking_id AS about_booking, NULL::uuid AS about_listing,
               'report_filed' AS event, 'report_filed:' || r.booking_id AS dedupe, true AS team,
               'A guest reported a problem' AS heading,
               left('Review the report about ' || r.listing_title || '.', 500) AS message
        FROM app.stay_reports r
        CROSS JOIN app.admin_accounts a
        WHERE r.status = 'open' AND r.created_at > now() - interval '3 days'
        UNION ALL
        SELECT r.guest_id, r.booking_id, NULL, 'report_received', 'report_received:' || r.booking_id, false,
               'We got your report',
               left('Our team is looking at the problem you reported at ' || r.listing_title || '.', 500)
        FROM app.stay_reports r
        WHERE r.status = 'open' AND r.created_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, NULL, s.listing_id, 'listing_paused',
               'listing_paused:' || s.listing_id || ':' || extract(epoch FROM s.created_at), false,
               'Your listing is paused',
               left(l.title || ' is not taking new bookings. Reason: ' || s.reason, 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        WHERE s.lifted_at IS NULL AND s.created_at > now() - interval '3 days'
        UNION ALL
        SELECT a.account_id, NULL, s.listing_id, 'listing_paused',
               'listing_paused:' || s.listing_id || ':' || extract(epoch FROM s.created_at), true,
               'A listing was paused',
               left(l.title || ' is paused. Reason: ' || s.reason, 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        CROSS JOIN app.admin_accounts a
        WHERE s.lifted_at IS NULL AND s.created_at > now() - interval '3 days' AND a.account_id <> s.host_id
        UNION ALL
        SELECT s.host_id, NULL, s.listing_id, 'listing_unpaused',
               'listing_unpaused:' || s.listing_id || ':' || extract(epoch FROM s.lifted_at), false,
               'Your listing is live again',
               left(l.title || ' can take bookings again.', 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        WHERE s.lifted_at > now() - interval '3 days'
        UNION ALL
        SELECT e.account_id, NULL, NULL, 'id_expiring',
               'id_expiring:' || e.verification_id || ':' || e.days_ahead, false,
               'Your ID check expires soon',
               'Verify your ID again before ' || to_char(e.expires_at, 'FMMon FMDD, YYYY') || ' to keep booking and hosting.'
        FROM (
            SELECT latest.account_id, latest.verification_id, latest.expires_at,
                   CASE WHEN latest.expires_at - now() <= interval '7 days' THEN 7 ELSE 30 END AS days_ahead
            FROM (
                SELECT DISTINCT ON (v.account_id) v.account_id, v.id AS verification_id,
                       COALESCE(v.last_event_at, v.updated_at) + interval '365 days' AS expires_at
                FROM app.identity_verifications v
                WHERE v.status = 'completed' AND v.revoked_at IS NULL
                  AND (v.review_state IS NULL OR v.review_state = 'cleared')
                ORDER BY v.account_id, COALESCE(v.last_event_at, v.updated_at) DESC
            ) latest
            WHERE latest.expires_at > now() AND latest.expires_at - now() <= interval '30 days'
        ) e
        UNION ALL
        SELECT v.account_id, NULL, NULL, 'identity_in_review', 'identity_in_review:' || v.id, false,
               'We are checking your ID',
               'Our team needs a closer look at your latest ID check.'
        FROM app.identity_verifications v
        WHERE v.review_state = 'pending' AND v.status = 'completed'
        UNION ALL
        SELECT a.account_id, NULL, NULL, 'identity_review', 'identity_review:' || v.id, true,
               'An ID check needs review',
               'An ID check is waiting for the team.'
        FROM app.identity_verifications v
        CROSS JOIN app.admin_accounts a
        WHERE v.review_state = 'pending' AND v.status = 'completed' AND a.account_id <> v.account_id
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_sent', 'payout_sent:' || s.booking_id, false,
               app.format_cents(s.payout_cents) || ' is on its way',
               left('Your payout for ' || l.title || ' is heading to your bank.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'settled' AND s.payout_cents > 0 AND s.stripe_transfer_id IS NOT NULL
          AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_setup_needed', 'payout_setup_needed:' || s.booking_id, false,
               'Set up payouts to get paid',
               left(app.format_cents(s.payout_cents) || ' from ' || l.title || ' is waiting. Add your bank details to receive it.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'awaiting_host' AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_on_hold', 'payout_on_hold:' || s.booking_id, false,
               'Your payout is on hold',
               left('We paused the payout for ' || l.title || ' while our team checks the payment. We will be in touch.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'blocked' AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.guest_id, s.booking_id, NULL, 'cashback_paid', 'cashback_paid:' || s.booking_id, false,
               'You got ' || app.format_cents(s.refund_due_cents) || ' back',
               left('Your cashback for ' || l.title || ' is on its way to your card. It can take 5 to 10 days to show up.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'settled' AND s.refund_due_cents > 0 AND s.stripe_refund_id IS NOT NULL
          AND s.refund_status = 'succeeded'
          AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT r.guest_id, r.booking_id, NULL, 'cashback_earned', 'cashback_earned:' || r.booking_id, false,
               'You earned ' || app.format_cents(r.amount_cents) || ' back',
               left('Cashback for ' || l.title || ' is on its way to your card.', 500)
        FROM app.booking_bundle_refunds r
        JOIN app.bookings b ON b.id = r.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE r.status = 'succeeded' AND r.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT t.guest_id, t.booking_id, NULL, 'photo_retake', 'photo_retake:' || t.booking_id, false,
               'Retake a checkout photo',
               left('One of your photos for ' || l.title || ' needs another try to earn your cashback.', 500)
        FROM app.booking_task_submissions t
        JOIN app.bookings b ON b.id = t.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE t.status = 'retake' AND t.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT l.host_id, t.booking_id, NULL, 'photos_waiting',
               'photos_waiting:' || t.booking_id || ':' || to_char(max(t.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD'),
               false,
               'Photos to review',
               left('Your guest at ' || l.title || ' sent ' || count(*) || CASE WHEN count(*) = 1 THEN ' photo' ELSE ' photos' END
                    || '. Review them so they get their cash back.', 500)
        FROM app.booking_task_submissions t
        JOIN app.bookings b ON b.id = t.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE t.status = 'checking' AND t.created_at > now() - interval '3 days'
        GROUP BY l.host_id, t.booking_id, l.title
    ),
    inserted AS (
        INSERT INTO app.notifications (id, account_id, booking_id, listing_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), w.recipient, w.about_booking, w.about_listing, w.event, w.dedupe, w.team,
               w.heading, w.message
        FROM wanted w
        ON CONFLICT DO NOTHING
        RETURNING account_id, booking_id, kind, title, body, for_team
    )
    SELECT i.account_id, i.booking_id, i.kind, i.title, i.body, i.for_team FROM inserted i;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.refunds_to_check(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_refund_checked(text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.settlement_refund_returned(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.team_failed_refunds(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.resolve_failed_refund(text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.refunds_to_check(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_refund_checked(text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.settlement_refund_returned(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.team_failed_refunds(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.resolve_failed_refund(text, text) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.queue_team_alerts()
RETURNS TABLE (account_id uuid, booking_id uuid, kind text, title text, body text, for_team boolean)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
#variable_conflict use_column
BEGIN

    INSERT INTO app.accounts (id)
    SELECT a.account_id FROM app.admin_accounts a
    ON CONFLICT (id) DO NOTHING;

    RETURN QUERY
    WITH wanted AS (
        SELECT a.account_id AS recipient, r.booking_id AS about_booking, NULL::uuid AS about_listing,
               'report_filed' AS event, 'report_filed:' || r.booking_id AS dedupe, true AS team,
               'A guest reported a problem' AS heading,
               left('Review the report about ' || r.listing_title || '.', 500) AS message
        FROM app.stay_reports r
        CROSS JOIN app.admin_accounts a
        WHERE r.status = 'open' AND r.created_at > now() - interval '3 days'
        UNION ALL
        SELECT r.guest_id, r.booking_id, NULL, 'report_received', 'report_received:' || r.booking_id, false,
               'We got your report',
               left('Our team is looking at the problem you reported at ' || r.listing_title || '.', 500)
        FROM app.stay_reports r
        WHERE r.status = 'open' AND r.created_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, NULL, s.listing_id, 'listing_paused',
               'listing_paused:' || s.listing_id || ':' || extract(epoch FROM s.created_at), false,
               'Your listing is paused',
               left(l.title || ' is not taking new bookings. Reason: ' || s.reason, 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        WHERE s.lifted_at IS NULL AND s.created_at > now() - interval '3 days'
        UNION ALL
        SELECT a.account_id, NULL, s.listing_id, 'listing_paused',
               'listing_paused:' || s.listing_id || ':' || extract(epoch FROM s.created_at), true,
               'A listing was paused',
               left(l.title || ' is paused. Reason: ' || s.reason, 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        CROSS JOIN app.admin_accounts a
        WHERE s.lifted_at IS NULL AND s.created_at > now() - interval '3 days' AND a.account_id <> s.host_id
        UNION ALL
        SELECT s.host_id, NULL, s.listing_id, 'listing_unpaused',
               'listing_unpaused:' || s.listing_id || ':' || extract(epoch FROM s.lifted_at), false,
               'Your listing is live again',
               left(l.title || ' can take bookings again.', 500)
        FROM app.listing_suspensions s
        JOIN app.listings l ON l.id = s.listing_id
        WHERE s.lifted_at > now() - interval '3 days'
        UNION ALL
        SELECT e.account_id, NULL, NULL, 'id_expiring',
               'id_expiring:' || e.verification_id || ':' || e.days_ahead, false,
               'Your ID check expires soon',
               'Verify your ID again before ' || to_char(e.expires_at, 'FMMon FMDD, YYYY') || ' to keep booking and hosting.'
        FROM (
            SELECT latest.account_id, latest.verification_id, latest.expires_at,
                   CASE WHEN latest.expires_at - now() <= interval '7 days' THEN 7 ELSE 30 END AS days_ahead
            FROM (
                SELECT DISTINCT ON (v.account_id) v.account_id, v.id AS verification_id,
                       COALESCE(v.last_event_at, v.updated_at) + interval '365 days' AS expires_at
                FROM app.identity_verifications v
                WHERE v.status = 'completed' AND v.revoked_at IS NULL
                  AND (v.review_state IS NULL OR v.review_state = 'cleared')
                ORDER BY v.account_id, COALESCE(v.last_event_at, v.updated_at) DESC
            ) latest
            WHERE latest.expires_at > now() AND latest.expires_at - now() <= interval '30 days'
        ) e
        UNION ALL
        SELECT v.account_id, NULL, NULL, 'identity_in_review', 'identity_in_review:' || v.id, false,
               'We are checking your ID',
               'Our team needs a closer look at your latest ID check.'
        FROM app.identity_verifications v
        WHERE v.review_state = 'pending' AND v.status = 'completed'
        UNION ALL
        SELECT a.account_id, NULL, NULL, 'identity_review', 'identity_review:' || v.id, true,
               'An ID check needs review',
               'An ID check is waiting for the team.'
        FROM app.identity_verifications v
        CROSS JOIN app.admin_accounts a
        WHERE v.review_state = 'pending' AND v.status = 'completed' AND a.account_id <> v.account_id
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_sent', 'payout_sent:' || s.booking_id, false,
               app.format_cents(s.payout_cents) || ' is on its way',
               left('Your payout for ' || l.title || ' is heading to your bank.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'settled' AND s.payout_cents > 0 AND s.stripe_transfer_id IS NOT NULL
          AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_setup_needed', 'payout_setup_needed:' || s.booking_id, false,
               'Set up payouts to get paid',
               left(app.format_cents(s.payout_cents) || ' from ' || l.title || ' is waiting. Add your bank details to receive it.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'awaiting_host' AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.host_id, s.booking_id, NULL, 'payout_on_hold', 'payout_on_hold:' || s.booking_id, false,
               'Your payout is on hold',
               left('We paused the payout for ' || l.title || ' while our team checks the payment. We will be in touch.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'blocked' AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT s.guest_id, s.booking_id, NULL, 'cashback_paid', 'cashback_paid:' || s.booking_id, false,
               'You got ' || app.format_cents(s.refund_due_cents) || ' back',
               left('Your cashback for ' || l.title || ' is on its way to your card. It can take 5 to 10 days to show up.', 500)
        FROM app.booking_settlements s
        JOIN app.bookings b ON b.id = s.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE s.status = 'settled' AND s.refund_due_cents > 0 AND s.stripe_refund_id IS NOT NULL
          AND s.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT r.guest_id, r.booking_id, NULL, 'cashback_earned', 'cashback_earned:' || r.booking_id, false,
               'You earned ' || app.format_cents(r.amount_cents) || ' back',
               left('Cashback for ' || l.title || ' is on its way to your card.', 500)
        FROM app.booking_bundle_refunds r
        JOIN app.bookings b ON b.id = r.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE r.status = 'succeeded' AND r.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT t.guest_id, t.booking_id, NULL, 'photo_retake', 'photo_retake:' || t.booking_id, false,
               'Retake a checkout photo',
               left('One of your photos for ' || l.title || ' needs another try to earn your cashback.', 500)
        FROM app.booking_task_submissions t
        JOIN app.bookings b ON b.id = t.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE t.status = 'retake' AND t.updated_at > now() - interval '3 days'
        UNION ALL
        SELECT l.host_id, t.booking_id, NULL, 'photos_waiting',
               'photos_waiting:' || t.booking_id || ':' || to_char(max(t.created_at) AT TIME ZONE 'UTC', 'YYYY-MM-DD'),
               false,
               'Photos to review',
               left('Your guest at ' || l.title || ' sent ' || count(*) || CASE WHEN count(*) = 1 THEN ' photo' ELSE ' photos' END
                    || '. Review them so they get their cash back.', 500)
        FROM app.booking_task_submissions t
        JOIN app.bookings b ON b.id = t.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE t.status = 'checking' AND t.created_at > now() - interval '3 days'
        GROUP BY l.host_id, t.booking_id, l.title
    ),
    inserted AS (
        INSERT INTO app.notifications (id, account_id, booking_id, listing_id, kind, event_key, for_team, title, body)
        SELECT gen_random_uuid(), w.recipient, w.about_booking, w.about_listing, w.event, w.dedupe, w.team,
               w.heading, w.message
        FROM wanted w
        ON CONFLICT DO NOTHING
        RETURNING account_id, booking_id, kind, title, body, for_team
    )
    SELECT i.account_id, i.booking_id, i.kind, i.title, i.body, i.for_team FROM inserted i;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.record_refund_event(
    refund_id text,
    intent_id text,
    new_status text,
    refund_cents integer,
    refund_source text
)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    paid record;
    failed boolean := new_status IN ('failed', 'canceled');
    alert_kind text;
    alert_title text;
    alert_body text;
BEGIN
    SELECT p.booking_id, p.status, l.title INTO paid
    FROM app.payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE p.stripe_payment_intent_id = intent_id;
    IF NOT FOUND THEN
        RETURN false;
    END IF;

    IF new_status = 'succeeded' AND refund_source = 'cancellation' THEN
        UPDATE app.booking_cancellations c
        SET refund_status = 'succeeded', stripe_refund_id = refund_id
        WHERE c.booking_id = paid.booking_id AND c.refund_status = 'pending';
    ELSIF new_status = 'succeeded' AND refund_source = 'report' THEN
        UPDATE app.stay_reports r
        SET refund_status = 'succeeded', stripe_refund_id = refund_id
        WHERE r.booking_id = paid.booking_id AND r.refund_status = 'pending';
    ELSIF failed AND refund_source = 'cancellation' THEN
        UPDATE app.booking_cancellations c
        SET refund_status = 'failed', stripe_refund_id = refund_id
        WHERE c.booking_id = paid.booking_id AND c.refund_status IN ('pending', 'succeeded')
          AND (c.stripe_refund_id IS NULL OR c.stripe_refund_id = refund_id);
    ELSIF failed AND refund_source = 'report' THEN
        UPDATE app.stay_reports r
        SET refund_status = 'failed', stripe_refund_id = refund_id
        WHERE r.booking_id = paid.booking_id AND r.refund_status IN ('pending', 'succeeded')
          AND (r.stripe_refund_id IS NULL OR r.stripe_refund_id = refund_id);
    END IF;

    IF failed THEN
        alert_kind := 'refund_failed';
        alert_title := 'A refund failed';
        alert_body := 'A refund of ' || app.format_cents(refund_cents) || ' for ' || paid.title
            || ' did not reach the guest. Check it in Stripe and send the money another way.';
    ELSIF refund_source = '' AND paid.status = 'succeeded' THEN
        alert_kind := 'refund_outside_app';
        alert_title := 'A refund was made outside the app';
        alert_body := app.format_cents(refund_cents) || ' was refunded for ' || paid.title
            || ' in Stripe. Check whether the host payout needs to change.';
    ELSE
        RETURN true;
    END IF;

    INSERT INTO app.notifications (id, account_id, booking_id, kind, event_key, for_team, title, body)
    SELECT gen_random_uuid(), a.account_id, paid.booking_id, alert_kind, alert_kind || ':' || refund_id, true,
           alert_title, left(alert_body, 500)
    FROM app.admin_accounts a
    JOIN app.accounts known ON known.id = a.account_id
    ON CONFLICT DO NOTHING;

    RETURN true;
END
$$;
-- +goose StatementEnd

DROP FUNCTION app.resolve_failed_refund(text, text);
DROP FUNCTION app.team_failed_refunds(integer);
DROP FUNCTION app.settlement_refund_returned(uuid);
DROP FUNCTION app.mark_refund_checked(text);
DROP FUNCTION app.refunds_to_check(integer);
DROP POLICY booking_settlements_refund_event_update ON app.booking_settlements;
DROP TABLE app.failed_refunds;

UPDATE app.stay_reports SET refund_status = 'succeeded' WHERE refund_status = 'returned';
UPDATE app.booking_cancellations SET refund_status = 'succeeded' WHERE refund_status = 'returned';

ALTER TABLE app.stay_reports
    DROP COLUMN refund_checked_at,
    DROP CONSTRAINT stay_reports_refund_status_check,
    ADD CONSTRAINT stay_reports_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed'));

ALTER TABLE app.booking_cancellations
    DROP COLUMN refund_checked_at,
    DROP CONSTRAINT booking_cancellations_refund_status_check,
    ADD CONSTRAINT booking_cancellations_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed'));

ALTER TABLE app.booking_settlements
    DROP COLUMN refund_checked_at,
    DROP COLUMN refund_status;
