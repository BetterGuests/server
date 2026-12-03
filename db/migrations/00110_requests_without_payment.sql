-- +goose Up

UPDATE app.bookings b
SET status = 'cancelled'
WHERE b.status = 'requested'
  AND NOT EXISTS (
      SELECT 1 FROM app.payments p
      WHERE p.booking_id = b.id AND p.status IN ('authorized', 'succeeded')
  );

UPDATE app.bookings SET status = 'confirmed' WHERE status = 'pending';

DROP POLICY bookings_update_host ON app.bookings;
CREATE POLICY bookings_update_host ON app.bookings
    FOR UPDATE TO __APP_ROLE__
    USING (
        status = 'requested'
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    )
    WITH CHECK (
        status IN ('confirmed', 'declined')
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    );

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.refuse_paused_approval()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF OLD.status = 'requested' AND NEW.status IN ('pending', 'confirmed') AND EXISTS (
        SELECT 1 FROM app.listing_suspensions s
        WHERE s.listing_id = NEW.listing_id AND s.lifted_at IS NULL
    ) THEN
        RAISE EXCEPTION 'listing is paused' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.refuse_banned_booking()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NOT (OLD.status = 'requested' AND NEW.status IN ('pending', 'confirmed')) THEN
            RETURN NEW;
        END IF;
    END IF;
    IF app.is_banned(NEW.guest_id)
       OR EXISTS (SELECT 1 FROM app.listings l WHERE l.id = NEW.listing_id AND app.is_banned(l.host_id)) THEN
        RAISE EXCEPTION 'account is banned' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.expired_booking_requests(batch_size integer)
RETURNS TABLE (booking_id uuid, guest_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.guest_id
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.status = 'requested'
      AND now() >= least(
          b.created_at + interval '12 hours',
          greatest(
              (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone,
              b.created_at + interval '1 hour'
          )
      )
    ORDER BY b.created_at
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.account_deletion_blockers()
RETURNS TABLE (reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT NULL::text, NULL::uuid, NULL::text WHERE false
$$;
-- +goose StatementEnd

ALTER TABLE app.stay_reports DROP CONSTRAINT IF EXISTS stay_reports_amount_cents_check;
ALTER TABLE app.stay_reports ADD CONSTRAINT stay_reports_amount_cents_check CHECK (amount_cents >= 0);
ALTER TABLE app.stay_reports ALTER COLUMN payment_intent_id DROP NOT NULL;

DROP POLICY stay_reports_insert ON app.stay_reports;
CREATE POLICY stay_reports_insert ON app.stay_reports
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id()
        AND status = 'open'
        AND refund_cents = 0
        AND EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = stay_reports.booking_id
              AND b.guest_id = app.current_user_id()
              AND b.status IN ('confirmed', 'completed')
              AND l.host_id = stay_reports.host_id
        )
    );

-- +goose Down

DROP POLICY stay_reports_insert ON app.stay_reports;
CREATE POLICY stay_reports_insert ON app.stay_reports
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id()
        AND status = 'open'
        AND refund_cents = 0
        AND EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.payments p ON p.booking_id = b.id
            WHERE b.id = stay_reports.booking_id
              AND b.guest_id = app.current_user_id()
              AND b.status IN ('confirmed', 'completed')
              AND p.status = 'succeeded'
              AND p.host_id = stay_reports.host_id
              AND p.amount_cents = stay_reports.amount_cents
              AND p.stripe_payment_intent_id = stay_reports.payment_intent_id
        )
    );

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.account_deletion_blockers()
RETURNS TABLE (reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT 'payment_open', b.id, l.title
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE (b.guest_id = app.current_user_id() AND b.status IN ('requested', 'pending'))
       OR (l.host_id = app.current_user_id() AND b.status = 'pending')
    UNION ALL
    SELECT 'refund_failed', b.id, l.title
    FROM app.failed_refunds f
    JOIN app.bookings b ON b.id = f.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.guest_id = app.current_user_id() AND f.resolved_at IS NULL
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.expired_booking_requests(batch_size integer)
RETURNS TABLE (booking_id uuid, guest_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.guest_id
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.payments p ON p.booking_id = b.id
    CROSS JOIN LATERAL (
        SELECT CASE WHEN p.status = 'authorized' THEN coalesce(p.last_event_at, b.created_at) ELSE b.created_at END AS asked_at
    ) asked
    WHERE b.status = 'requested'
      AND now() >= least(
          asked.asked_at + interval '12 hours',
          greatest(
              (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone,
              asked.asked_at + interval '1 hour'
          )
      )
    ORDER BY b.created_at
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.refuse_banned_booking()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NOT (OLD.status = 'requested' AND NEW.status = 'pending') THEN
            RETURN NEW;
        END IF;
    END IF;
    IF app.is_banned(NEW.guest_id)
       OR EXISTS (SELECT 1 FROM app.listings l WHERE l.id = NEW.listing_id AND app.is_banned(l.host_id)) THEN
        RAISE EXCEPTION 'account is banned' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.refuse_paused_approval()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF OLD.status = 'requested' AND NEW.status = 'pending' AND EXISTS (
        SELECT 1 FROM app.listing_suspensions s
        WHERE s.listing_id = NEW.listing_id AND s.lifted_at IS NULL
    ) THEN
        RAISE EXCEPTION 'listing is paused' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

DROP POLICY bookings_update_host ON app.bookings;
CREATE POLICY bookings_update_host ON app.bookings
    FOR UPDATE TO __APP_ROLE__
    USING (
        status = 'requested'
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    )
    WITH CHECK (
        status IN ('pending', 'declined')
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    );
