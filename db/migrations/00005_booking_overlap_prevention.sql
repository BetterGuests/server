-- +goose Up

CREATE EXTENSION IF NOT EXISTS btree_gist;

ALTER TABLE app.bookings
    ADD CONSTRAINT bookings_no_overlap
    EXCLUDE USING gist (
        listing_id WITH =,
        daterange(starts_on, ends_on, '[)') WITH &&
    )
    WHERE (status IN ('pending', 'confirmed'));

-- +goose Down

ALTER TABLE app.bookings DROP CONSTRAINT IF EXISTS bookings_no_overlap;
