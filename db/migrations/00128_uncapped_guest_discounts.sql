-- +goose Up

ALTER TABLE app.host_discount_tiers
    DROP CONSTRAINT host_discount_tiers_percent_check,
    ADD CONSTRAINT host_discount_tiers_percent_check CHECK (percent BETWEEN 0 AND 100);

ALTER TABLE app.bookings
    DROP CONSTRAINT bookings_discount_percent_range,
    ADD CONSTRAINT bookings_discount_percent_range CHECK (discount_percent BETWEEN 0 AND 100);

-- +goose Down

ALTER TABLE app.host_discount_tiers
    DROP CONSTRAINT host_discount_tiers_percent_check,
    ADD CONSTRAINT host_discount_tiers_percent_check CHECK (percent BETWEEN 0 AND 20) NOT VALID;

ALTER TABLE app.bookings
    DROP CONSTRAINT bookings_discount_percent_range,
    ADD CONSTRAINT bookings_discount_percent_range CHECK (discount_percent BETWEEN 0 AND 20) NOT VALID;
