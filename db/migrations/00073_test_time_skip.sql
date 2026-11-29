-- +goose Up

CREATE POLICY bookings_test_skip_update ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (app.is_admin() AND app.is_admin_account(guest_id))
    WITH CHECK (app.is_admin() AND app.is_admin_account(guest_id));

CREATE POLICY listings_test_skip_update ON app.listings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (app.is_admin() AND app.is_admin_account(host_id))
    WITH CHECK (app.is_admin() AND app.is_admin_account(host_id));

-- +goose StatementBegin
CREATE FUNCTION app.test_booking(target_booking uuid)
RETURNS TABLE (status text, nights integer, time_zone text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.status::text, b.ends_on - b.starts_on, l.time_zone
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.id = target_booking
      AND app.is_admin()
      AND app.current_user_id() IN (b.guest_id, l.host_id)
      AND app.is_admin_account(b.guest_id)
      AND app.is_admin_account(l.host_id)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.move_test_booking(
    target_booking uuid,
    new_starts_on date,
    new_ends_on date,
    new_check_out_time time
)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF NOT EXISTS (SELECT 1 FROM app.test_booking(target_booking)) THEN
        RETURN false;
    END IF;
    UPDATE app.listings l SET check_out_time = new_check_out_time
    FROM app.bookings b
    WHERE b.id = target_booking AND l.id = b.listing_id;
    UPDATE app.bookings SET starts_on = new_starts_on, ends_on = new_ends_on
    WHERE id = target_booking;
    RETURN true;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.test_booking(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.move_test_booking(uuid, date, date, time) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.test_booking(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.move_test_booking(uuid, date, date, time) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.move_test_booking(uuid, date, date, time);
DROP FUNCTION app.test_booking(uuid);
DROP POLICY listings_test_skip_update ON app.listings;
DROP POLICY bookings_test_skip_update ON app.bookings;
