-- +goose Up

CREATE TABLE app.listing_payment_links (
    listing_id uuid        PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    url        text        NOT NULL CHECK (url ~ '^https://' AND length(url) BETWEEN 12 AND 2000),
    updated_at timestamptz NOT NULL DEFAULT now()
);

ALTER TABLE app.listing_payment_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_payment_links FORCE ROW LEVEL SECURITY;

CREATE POLICY listing_payment_links_select ON app.listing_payment_links
    FOR SELECT TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_payment_links_insert ON app.listing_payment_links
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_payment_links_update ON app.listing_payment_links
    FOR UPDATE TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_payment_links_delete ON app.listing_payment_links
    FOR DELETE TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = listing_id AND l.host_id = app.current_user_id()
    ));
CREATE POLICY listing_payment_links_migrator_select ON app.listing_payment_links
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON app.listing_payment_links TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.booking_payment_link(target_booking uuid)
RETURNS text
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.url
    FROM app.bookings b
    JOIN app.listing_payment_links p ON p.listing_id = b.listing_id
    WHERE b.id = target_booking
      AND b.guest_id = app.current_user_id()
      AND b.status = 'confirmed'
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.booking_payment_link(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.booking_payment_link(uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.booking_payment_link(uuid);
DROP TABLE app.listing_payment_links;
