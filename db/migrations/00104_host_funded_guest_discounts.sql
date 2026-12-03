-- +goose Up

CREATE TABLE app.host_discount_tiers (
    id      uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    host_id uuid    NOT NULL REFERENCES app.accounts (id),
    tier    text    NOT NULL CHECK (tier IN ('new', 'good', 'great', 'top')),
    percent integer NOT NULL CHECK (percent BETWEEN 0 AND 20),
    CONSTRAINT host_discount_tiers_one_per_tier UNIQUE (host_id, tier)
);

CREATE INDEX host_discount_tiers_host_id_idx ON app.host_discount_tiers (host_id);

ALTER TABLE app.host_discount_tiers ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_discount_tiers FORCE ROW LEVEL SECURITY;

CREATE POLICY host_discount_tiers_select ON app.host_discount_tiers
    FOR SELECT TO __APP_ROLE__
    USING (host_id = app.current_user_id());

CREATE POLICY host_discount_tiers_migrator_select ON app.host_discount_tiers
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY host_discount_tiers_insert ON app.host_discount_tiers
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (host_id = app.current_user_id());

CREATE POLICY host_discount_tiers_update ON app.host_discount_tiers
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id())
    WITH CHECK (host_id = app.current_user_id());

CREATE POLICY host_discount_tiers_delete ON app.host_discount_tiers
    FOR DELETE TO __APP_ROLE__
    USING (host_id = app.current_user_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON app.host_discount_tiers TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.host_discount_percents(target_host uuid)
RETURNS TABLE (tier text, percent integer)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT d.tier, d.percent FROM app.host_discount_tiers d WHERE d.host_id = target_host
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.guest_tier_facts(target_guest uuid)
RETURNS TABLE (
    banned boolean,
    completed_stays integer,
    review_count integer,
    average_rating double precision,
    recent_cancellations integer
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT
        EXISTS (SELECT 1 FROM app.account_bans b WHERE b.account_id = target_guest AND b.lifted_at IS NULL),
        (SELECT count(*) FROM app.bookings k WHERE k.guest_id = target_guest AND k.status = 'completed')::integer,
        (SELECT count(*) FROM app.guest_reviews g WHERE g.guest_id = target_guest AND g.published_at IS NOT NULL)::integer,
        COALESCE((SELECT avg(g.rating) FROM app.guest_reviews g WHERE g.guest_id = target_guest AND g.published_at IS NOT NULL), 0)::double precision,
        (SELECT count(*) FROM app.booking_cancellations c
         WHERE c.guest_id = target_guest AND c.cancelled_by = 'guest' AND c.created_at >= now() - interval '365 days')::integer
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.host_discount_percents(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.guest_tier_facts(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.host_discount_percents(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.guest_tier_facts(uuid) TO __APP_ROLE__;

ALTER TABLE app.bookings
    ADD COLUMN discount_percent integer NOT NULL DEFAULT 0
        CONSTRAINT bookings_discount_percent_range CHECK (discount_percent BETWEEN 0 AND 20),
    ADD COLUMN discount_cents integer NOT NULL DEFAULT 0
        CONSTRAINT bookings_discount_cents_not_negative CHECK (discount_cents >= 0);

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.lock_booking_price()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
DECLARE
    listing_host uuid;
    full_stay integer;
BEGIN
    SELECT l.nightly_price_cents, l.host_id INTO NEW.nightly_price_cents, listing_host
    FROM app.listings l
    WHERE l.id = NEW.listing_id;

    SELECT CASE WHEN bool_and(n.price_cents IS NOT NULL) THEN sum(n.price_cents)::integer END,
           CASE WHEN bool_and(n.price_cents IS NOT NULL) THEN array_agg(n.price_cents ORDER BY n.night) END
    INTO full_stay, NEW.night_prices_cents
    FROM app.stay_night_prices(NEW.listing_id, NEW.starts_on, NEW.ends_on) n;

    IF full_stay IS NULL OR NEW.guest_id = listing_host THEN
        NEW.discount_percent := 0;
    END IF;
    NEW.discount_cents := (COALESCE(full_stay, 0)::bigint * NEW.discount_percent + 50) / 100;
    NEW.stay_cents := full_stay - NEW.discount_cents;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose Down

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

ALTER TABLE app.bookings
    DROP COLUMN discount_cents,
    DROP COLUMN discount_percent;

DROP FUNCTION app.guest_tier_facts(uuid);
DROP FUNCTION app.host_discount_percents(uuid);
DROP TABLE app.host_discount_tiers;
