-- +goose Up

-- A host's approval moves a request straight to 'confirmed'. The check that
-- keeps bookings off dates blocked by a synced calendar only fired on
-- 'requested' -> 'pending', so a stay booked on another site after the
-- request was sent could still be confirmed. Fire it on approval too.
DROP TRIGGER bookings_keep_off_blocked_dates_approval ON app.bookings;
CREATE TRIGGER bookings_keep_off_blocked_dates_approval
    BEFORE UPDATE OF status ON app.bookings
    FOR EACH ROW
    WHEN (OLD.status = 'requested' AND NEW.status IN ('pending', 'confirmed'))
    EXECUTE FUNCTION app.keep_bookings_off_blocked_dates();

-- +goose Down

DROP TRIGGER bookings_keep_off_blocked_dates_approval ON app.bookings;
CREATE TRIGGER bookings_keep_off_blocked_dates_approval
    BEFORE UPDATE OF status ON app.bookings
    FOR EACH ROW
    WHEN (OLD.status = 'requested' AND NEW.status = 'pending')
    EXECUTE FUNCTION app.keep_bookings_off_blocked_dates();
