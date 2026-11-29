-- +goose Up

ALTER TABLE app.listings ALTER COLUMN check_in_time SET DEFAULT '15:00';

DROP POLICY listings_test_skip_update ON app.listings;
DROP POLICY bookings_test_skip_update ON app.bookings;

CREATE POLICY bookings_test_skip_update ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (
        guest_id = app.current_user_id()
        OR EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    )
    WITH CHECK (
        guest_id = app.current_user_id()
        OR EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    );

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.test_booking(target_booking uuid)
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
      AND app.current_user_id() IN (b.guest_id, l.host_id)
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.test_booking(target_booking uuid)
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

DROP POLICY bookings_test_skip_update ON app.bookings;

CREATE POLICY bookings_test_skip_update ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (app.is_admin() AND app.is_admin_account(guest_id))
    WITH CHECK (app.is_admin() AND app.is_admin_account(guest_id));

CREATE POLICY listings_test_skip_update ON app.listings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (app.is_admin() AND app.is_admin_account(host_id))
    WITH CHECK (app.is_admin() AND app.is_admin_account(host_id));

ALTER TABLE app.listings ALTER COLUMN check_in_time SET DEFAULT '16:00';
