-- +goose Up

CREATE TABLE app.listing_airbnb_prices (
    listing_id     uuid        PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    url            text        NOT NULL CHECK (url ~ '^https://www\.airbnb\.com/rooms/[0-9]{1,30}$'),
    nightly_cents  integer     NOT NULL CHECK (nightly_cents BETWEEN 0 AND 10000000),
    cleaning_cents integer     NOT NULL DEFAULT 0 CHECK (cleaning_cents BETWEEN 0 AND 10000000),
    guest_fee_bps  integer     NOT NULL DEFAULT 0 CHECK (guest_fee_bps BETWEEN 0 AND 3000),
    updated_at     timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE app.listing_airbnb_prices ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_airbnb_prices FORCE ROW LEVEL SECURITY;

CREATE POLICY listing_airbnb_prices_select ON app.listing_airbnb_prices
    FOR SELECT TO __APP_ROLE__
    USING (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id));
CREATE POLICY listing_airbnb_prices_insert ON app.listing_airbnb_prices
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_airbnb_prices_update ON app.listing_airbnb_prices
    FOR UPDATE TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_airbnb_prices_delete ON app.listing_airbnb_prices
    FOR DELETE TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));

GRANT SELECT, INSERT, UPDATE, DELETE ON app.listing_airbnb_prices TO __APP_ROLE__;

-- +goose Down

DROP TABLE app.listing_airbnb_prices;
