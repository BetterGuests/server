-- +goose Up
ALTER TABLE app.bookings
    ADD COLUMN decline_reason text CHECK (length(decline_reason) BETWEEN 1 AND 500);

GRANT UPDATE (decline_reason) ON app.bookings TO __APP_ROLE__;

-- +goose Down
ALTER TABLE app.bookings DROP COLUMN decline_reason;
