-- +goose Up

-- +goose StatementBegin
CREATE FUNCTION app.booking_approved_at(target_booking_id uuid)
RETURNS timestamptz
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.decided_at FROM app.bookings b WHERE b.id = target_booking_id
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.booking_approved_at(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.booking_approved_at(uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.booking_approved_at(uuid);
