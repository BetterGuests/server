-- +goose Up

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

REVOKE ALL ON app.host_payout_accounts FROM __APP_ROLE__;

-- +goose Down

GRANT SELECT, INSERT ON app.host_payout_accounts TO __APP_ROLE__;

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
    UNION ALL
    SELECT 'payout_owed', b.id, l.title
    FROM app.payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.booking_settlements s ON s.booking_id = b.id
    LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id
    WHERE p.host_id = app.current_user_id()
      AND p.status = 'succeeded'
      AND s.status IS DISTINCT FROM 'settled'
      AND (
        b.status IN ('confirmed', 'completed')
        OR (b.status = 'cancelled' AND c.refund_cents < c.amount_cents)
      )
$$;
-- +goose StatementEnd

