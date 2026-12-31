-- +goose Up

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.failed_host_fee_charges(batch_size integer, min_age_seconds integer, only_host uuid)
RETURNS TABLE (booking_id uuid, host_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.booking_id, c.host_id
    FROM app.host_fee_charges c
    WHERE c.status = 'failed'
      AND c.updated_at <= now() - make_interval(secs => min_age_seconds)
      AND (only_host IS NULL OR c.host_id = only_host)
      AND (
          only_host IS NOT NULL
          OR c.claimed_at IS NOT NULL
          OR (c.attempts < 8 AND c.updated_at <= now() - make_interval(days => c.attempts - 1))
      )
    ORDER BY c.updated_at
    LIMIT batch_size
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.failed_host_fee_charges(batch_size integer, min_age_seconds integer, only_host uuid)
RETURNS TABLE (booking_id uuid, host_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.booking_id, c.host_id
    FROM app.host_fee_charges c
    WHERE c.status = 'failed'
      AND c.updated_at <= now() - make_interval(secs => min_age_seconds)
      AND (only_host IS NULL OR c.host_id = only_host)
    ORDER BY c.updated_at
    LIMIT batch_size
$$;
-- +goose StatementEnd
