-- +goose Up

-- Set while one worker is charging a host fee, so no other worker charges the
-- same booking and a crash halfway leaves a row that gets checked and retried.
ALTER TABLE app.host_fee_charges ADD COLUMN claimed_at timestamptz;

-- True from the moment a stay is cancelled until the host has the fee back.
ALTER TABLE app.host_fee_charges ADD COLUMN refund_due boolean NOT NULL DEFAULT false;
CREATE INDEX host_fee_charges_refund_due_idx ON app.host_fee_charges (created_at) WHERE refund_due;

-- Random order, so a few refunds that keep failing cannot block the rest.
-- +goose StatementBegin
CREATE FUNCTION app.due_host_fee_refunds(batch_size integer, min_age_seconds integer)
RETURNS TABLE (booking_id uuid, host_id uuid)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.booking_id, c.host_id
    FROM app.host_fee_charges c
    WHERE c.refund_due AND c.updated_at <= now() - make_interval(secs => min_age_seconds)
    ORDER BY random()
    LIMIT batch_size
$$;
-- +goose StatementEnd
REVOKE ALL ON FUNCTION app.due_host_fee_refunds(integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.due_host_fee_refunds(integer, integer) TO __APP_ROLE__;

-- A first charge that is still running is not a failed payment.
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.host_billing_on_hold(target_host uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.host_fee_charges c
        WHERE c.host_id = target_host AND c.status = 'failed'
          AND NOT (c.attempts = 1 AND c.claimed_at IS NOT NULL AND c.claimed_at > now() - interval '5 minutes')
    )
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.host_billing_on_hold(target_host uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.host_fee_charges c
        WHERE c.host_id = target_host AND c.status = 'failed'
    )
$$;
-- +goose StatementEnd

DROP FUNCTION app.due_host_fee_refunds(integer, integer);
ALTER TABLE app.host_fee_charges DROP COLUMN refund_due;
ALTER TABLE app.host_fee_charges DROP COLUMN claimed_at;
