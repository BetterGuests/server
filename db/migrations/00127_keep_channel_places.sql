-- +goose Up

ALTER TABLE app.listing_channel_properties
    DROP CONSTRAINT listing_channel_properties_listing_id_fkey,
    ADD CONSTRAINT listing_channel_properties_listing_id_fkey
        FOREIGN KEY (listing_id) REFERENCES app.listings (id) ON DELETE RESTRICT;

-- +goose Down

ALTER TABLE app.listing_channel_properties
    DROP CONSTRAINT listing_channel_properties_listing_id_fkey,
    ADD CONSTRAINT listing_channel_properties_listing_id_fkey
        FOREIGN KEY (listing_id) REFERENCES app.listings (id) ON DELETE CASCADE;
