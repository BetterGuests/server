-- +goose Up

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_refund_status_check,
    ADD CONSTRAINT booking_cancellations_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed'));

ALTER TABLE app.stay_reports
    DROP CONSTRAINT stay_reports_refund_status_check,
    ADD CONSTRAINT stay_reports_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded', 'failed'));

ALTER TABLE app.payments ADD COLUMN rechecked_at timestamptz;

CREATE INDEX payments_unconfirmed_idx
    ON app.payments (rechecked_at NULLS FIRST, updated_at)
    WHERE status <> 'succeeded' AND status <> 'canceled';

CREATE POLICY booking_cancellations_refund_event_update ON app.booking_cancellations
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY stay_reports_refund_event_update ON app.stay_reports
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY payments_recheck_update ON app.payments
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

-- +goose StatementBegin
CREATE FUNCTION app.record_refund_event(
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

-- +goose StatementBegin
CREATE FUNCTION app.unconfirmed_payments(batch_size integer)
RETURNS TABLE (booking_id uuid, guest_id uuid, payment_intent_id text, status text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.booking_id, p.guest_id, p.stripe_payment_intent_id, p.status
    FROM app.payments p
    JOIN app.bookings b ON b.id = p.booking_id
    WHERE p.status <> 'succeeded' AND p.status <> 'canceled'
      AND b.status IN ('requested', 'pending')
      AND p.updated_at < now() - interval '2 minutes'
      AND (p.rechecked_at IS NULL OR p.rechecked_at < now() - interval '5 minutes')
    ORDER BY p.rechecked_at NULLS FIRST, p.updated_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.mark_payment_rechecked(intent_id text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.payments p
    SET rechecked_at = now()
    WHERE p.stripe_payment_intent_id = intent_id
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_refund_event(text, text, text, integer, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.unconfirmed_payments(integer) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.mark_payment_rechecked(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_refund_event(text, text, text, integer, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.unconfirmed_payments(integer) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.mark_payment_rechecked(text) TO __APP_ROLE__;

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
                     'user_report_filed', 'payment_disputed',
                     'refund_failed', 'refund_outside_app')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

-- +goose Down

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
                     'user_report_filed', 'payment_disputed')
      AND (NOT n.for_team OR a.account_id IS NOT NULL)
    ORDER BY n.email_attempts, n.created_at
    LIMIT least(greatest(batch_size, 1), 200)
$$;
-- +goose StatementEnd

DROP FUNCTION app.mark_payment_rechecked(text);
DROP FUNCTION app.unconfirmed_payments(integer);
DROP FUNCTION app.record_refund_event(text, text, text, integer, text);
DROP POLICY payments_recheck_update ON app.payments;
DROP POLICY stay_reports_refund_event_update ON app.stay_reports;
DROP POLICY booking_cancellations_refund_event_update ON app.booking_cancellations;
DROP INDEX app.payments_unconfirmed_idx;
ALTER TABLE app.payments DROP COLUMN rechecked_at;

UPDATE app.stay_reports SET refund_status = 'pending', stripe_refund_id = NULL WHERE refund_status = 'failed';
UPDATE app.booking_cancellations SET refund_status = 'pending', stripe_refund_id = NULL WHERE refund_status = 'failed';

ALTER TABLE app.stay_reports
    DROP CONSTRAINT stay_reports_refund_status_check,
    ADD CONSTRAINT stay_reports_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded'));

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_refund_status_check,
    ADD CONSTRAINT booking_cancellations_refund_status_check
        CHECK (refund_status IN ('none', 'pending', 'succeeded'));
