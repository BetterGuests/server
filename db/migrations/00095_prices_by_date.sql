-- +goose Up

CREATE TABLE app.listing_night_rates (
    listing_id     uuid    NOT NULL REFERENCES app.listings (id) ON DELETE CASCADE,
    night          date    NOT NULL,
    price_cents    integer CHECK (price_cents IS NULL OR price_cents BETWEEN 100 AND 10000000),
    minimum_nights integer CHECK (minimum_nights IS NULL OR minimum_nights BETWEEN 1 AND 90),
    PRIMARY KEY (listing_id, night),
    CONSTRAINT listing_night_rates_change_something CHECK (price_cents IS NOT NULL OR minimum_nights IS NOT NULL)
);

ALTER TABLE app.listing_night_rates ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_night_rates FORCE ROW LEVEL SECURITY;

CREATE POLICY listing_night_rates_select ON app.listing_night_rates
    FOR SELECT TO __APP_ROLE__
    USING (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id));

CREATE POLICY listing_night_rates_host_insert ON app.listing_night_rates
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id()));

CREATE POLICY listing_night_rates_host_update ON app.listing_night_rates
    FOR UPDATE TO __APP_ROLE__
    USING (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id()))
    WITH CHECK (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id()));

CREATE POLICY listing_night_rates_host_delete ON app.listing_night_rates
    FOR DELETE TO __APP_ROLE__
    USING (EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id()));

GRANT SELECT, INSERT, UPDATE, DELETE ON app.listing_night_rates TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.stay_night_prices(target_listing_id uuid, first_night date, checkout date)
RETURNS TABLE (night date, price_cents integer)
LANGUAGE sql
STABLE
SET search_path = pg_catalog
AS $$
    SELECT first_night + step, COALESCE(r.price_cents, l.nightly_price_cents)
    FROM app.listings l
    CROSS JOIN generate_series(0, checkout - first_night - 1) AS step
    LEFT JOIN app.listing_night_rates r ON r.listing_id = l.id AND r.night = first_night + step
    WHERE l.id = target_listing_id
    ORDER BY step
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_night_prices(uuid, date, date) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_night_prices(uuid, date, date) TO __APP_ROLE__;

ALTER TABLE app.bookings
    ADD COLUMN stay_cents integer
        CONSTRAINT bookings_stay_cents_positive CHECK (stay_cents IS NULL OR stay_cents > 0),
    ADD COLUMN night_prices_cents integer[];

ALTER TABLE app.bookings NO FORCE ROW LEVEL SECURITY;

UPDATE app.bookings
SET stay_cents = nightly_price_cents * (ends_on - starts_on),
    night_prices_cents = array_fill(nightly_price_cents, ARRAY[ends_on - starts_on])
WHERE nightly_price_cents IS NOT NULL;

ALTER TABLE app.bookings FORCE ROW LEVEL SECURITY;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.lock_booking_price()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    SELECT l.nightly_price_cents INTO NEW.nightly_price_cents
    FROM app.listings l
    WHERE l.id = NEW.listing_id;

    SELECT CASE WHEN bool_and(n.price_cents IS NOT NULL) THEN sum(n.price_cents)::integer END,
           CASE WHEN bool_and(n.price_cents IS NOT NULL) THEN array_agg(n.price_cents ORDER BY n.night) END
    INTO NEW.stay_cents, NEW.night_prices_cents
    FROM app.stay_night_prices(NEW.listing_id, NEW.starts_on, NEW.ends_on) n;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.require_payment_to_include_cleaning_fee()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.id = NEW.booking_id
          AND (b.cleaning_fee_cents > 0 OR b.stay_cents <> b.nightly_price_cents * (b.ends_on - b.starts_on))
          AND NEW.amount_cents - NEW.guest_fee_cents <> b.stay_cents + b.cleaning_fee_cents
    ) THEN
        RAISE EXCEPTION 'the payment does not match the price agreed at booking' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.require_payment_to_include_cleaning_fee()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.id = NEW.booking_id
          AND b.cleaning_fee_cents > 0
          AND NEW.amount_cents - NEW.guest_fee_cents
              <> b.nightly_price_cents * (b.ends_on - b.starts_on) + b.cleaning_fee_cents
    ) THEN
        RAISE EXCEPTION 'the payment does not match the price agreed at booking' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.lock_booking_price()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    SELECT l.nightly_price_cents INTO NEW.nightly_price_cents
    FROM app.listings l
    WHERE l.id = NEW.listing_id;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

ALTER TABLE app.bookings
    DROP COLUMN night_prices_cents,
    DROP COLUMN stay_cents;

DROP FUNCTION app.stay_night_prices(uuid, date, date);
DROP TABLE app.listing_night_rates;
