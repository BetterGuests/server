-- +goose Up

ALTER TABLE app.listings
    ADD COLUMN booking_url text CHECK (length(booking_url) <= 2000 AND booking_url LIKE 'https://_%');

-- +goose Down

ALTER TABLE app.listings
    DROP COLUMN booking_url;
