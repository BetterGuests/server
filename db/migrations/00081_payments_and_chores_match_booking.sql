-- +goose Up
-- payments and booking_task_submissions copy guest_id (and payments host_id)
-- from the booking, but their policies only checked guest_id = current user.
-- A signed-in account could write a payment or chore photo row for someone
-- else's booking, naming any host. Tie the copied columns to the booking: the
-- guest must be the booking's guest and the host the listing's host.

-- +goose StatementBegin
CREATE FUNCTION app.is_booking_party(target_booking uuid, target_guest uuid, target_host uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1
        FROM app.bookings b
        JOIN app.listings l ON l.id = b.listing_id
        WHERE b.id = target_booking
          AND b.guest_id = target_guest
          AND (target_host IS NULL OR l.host_id = target_host)
    )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.is_booking_party(uuid, uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.is_booking_party(uuid, uuid, uuid) TO __APP_ROLE__;

DROP POLICY payments_insert ON app.payments;
CREATE POLICY payments_insert ON app.payments
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id() AND status = 'pending'
        AND app.is_booking_party(booking_id, guest_id, host_id)
    );

DROP POLICY payments_update ON app.payments;
CREATE POLICY payments_update ON app.payments
    FOR UPDATE TO __APP_ROLE__
    USING (guest_id = app.current_user_id())
    WITH CHECK (
        guest_id = app.current_user_id()
        AND app.is_booking_party(booking_id, guest_id, host_id)
    );

DROP POLICY booking_task_submissions_insert ON app.booking_task_submissions;
CREATE POLICY booking_task_submissions_insert ON app.booking_task_submissions
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id() AND status = 'checking'
        AND app.is_booking_party(booking_id, guest_id, NULL)
    );

DROP POLICY booking_task_submissions_update_guest ON app.booking_task_submissions;
CREATE POLICY booking_task_submissions_update_guest ON app.booking_task_submissions
    FOR UPDATE TO __APP_ROLE__
    USING (guest_id = app.current_user_id() AND status = 'retake')
    WITH CHECK (
        guest_id = app.current_user_id() AND status = 'checking'
        AND app.is_booking_party(booking_id, guest_id, NULL)
    );

-- +goose Down
DROP POLICY booking_task_submissions_update_guest ON app.booking_task_submissions;
CREATE POLICY booking_task_submissions_update_guest ON app.booking_task_submissions
    FOR UPDATE TO __APP_ROLE__
    USING (guest_id = app.current_user_id() AND status = 'retake')
    WITH CHECK (guest_id = app.current_user_id() AND status = 'checking');

DROP POLICY booking_task_submissions_insert ON app.booking_task_submissions;
CREATE POLICY booking_task_submissions_insert ON app.booking_task_submissions
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (guest_id = app.current_user_id() AND status = 'checking');

DROP POLICY payments_update ON app.payments;
CREATE POLICY payments_update ON app.payments
    FOR UPDATE TO __APP_ROLE__
    USING (guest_id = app.current_user_id())
    WITH CHECK (guest_id = app.current_user_id());

DROP POLICY payments_insert ON app.payments;
CREATE POLICY payments_insert ON app.payments
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (guest_id = app.current_user_id() AND status = 'pending');

DROP FUNCTION app.is_booking_party(uuid, uuid, uuid);
