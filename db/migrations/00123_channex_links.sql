-- +goose Up

ALTER TABLE app.listing_calendar_feeds
    ADD COLUMN source text NOT NULL DEFAULT 'ical' CHECK (source IN ('ical', 'channex'));

CREATE TABLE app.listing_channex_links (
    listing_id       uuid PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    host_id          uuid NOT NULL REFERENCES app.accounts (id),
    feed_id          uuid NOT NULL,
    code             text UNIQUE CHECK (length(code) BETWEEN 20 AND 60),
    has_availability boolean NOT NULL DEFAULT false,
    tested_at        timestamptz,
    last_update_at   timestamptz,
    problem          text NOT NULL DEFAULT '' CHECK (length(problem) <= 300),
    created_at       timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (feed_id, listing_id)
        REFERENCES app.listing_calendar_feeds (id, listing_id) ON DELETE CASCADE
);

CREATE INDEX listing_channex_links_host_id_idx ON app.listing_channex_links (host_id);
CREATE INDEX listing_channex_links_feed_idx ON app.listing_channex_links (feed_id, listing_id);

CREATE TABLE app.listing_channex_nights (
    listing_id          uuid NOT NULL REFERENCES app.listing_channex_links (listing_id) ON DELETE CASCADE,
    night               date NOT NULL,
    sold_out            boolean,
    stop_sell           boolean,
    closed_to_arrival   boolean,
    closed_to_departure boolean,
    max_stay            integer CHECK (max_stay BETWEEN 0 AND 1000),
    sets_price          boolean NOT NULL DEFAULT false,
    PRIMARY KEY (listing_id, night)
);

ALTER TABLE app.listing_channex_links ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_channex_links FORCE ROW LEVEL SECURITY;
ALTER TABLE app.listing_channex_nights ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_channex_nights FORCE ROW LEVEL SECURITY;

CREATE POLICY listing_channex_links_select ON app.listing_channex_links
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY listing_channex_links_insert ON app.listing_channex_links
    FOR INSERT TO __APP_ROLE__ WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id = app.current_user_id())
    );
CREATE POLICY listing_channex_links_update ON app.listing_channex_links
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY listing_channex_links_migrator_select ON app.listing_channex_links
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY listing_channex_nights_host ON app.listing_channex_nights
    FOR ALL TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.listing_channex_links k
        WHERE k.listing_id = listing_channex_nights.listing_id AND k.host_id = app.current_user_id()
    ))
    WITH CHECK (EXISTS (
        SELECT 1 FROM app.listing_channex_links k
        WHERE k.listing_id = listing_channex_nights.listing_id AND k.host_id = app.current_user_id()
    ));
CREATE POLICY listing_channex_nights_migrator_select ON app.listing_channex_nights
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

GRANT SELECT, INSERT ON app.listing_channex_links TO __APP_ROLE__;
GRANT UPDATE (code, has_availability, tested_at, last_update_at, problem) ON app.listing_channex_links TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE, DELETE ON app.listing_channex_nights TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.channex_link(link_code text)
RETURNS TABLE (listing_id uuid, host_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT k.listing_id, k.host_id FROM app.listing_channex_links k WHERE k.code = link_code
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.channex_link(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.channex_link(text) TO __APP_ROLE__;

-- The calendar sweep downloads each feed's address. Channex pushes to us, so there is nothing to download.
-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.claim_due_calendar_feeds(not_attempted_since timestamptz, batch_size integer)
RETURNS TABLE (id uuid, listing_id uuid, host_id uuid, url text)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.listing_calendar_feeds f
    SET last_attempt_at = now()
    WHERE f.id IN (
        SELECT due.id FROM app.listing_calendar_feeds due
        WHERE due.source = 'ical'
          AND (due.last_attempt_at IS NULL OR due.last_attempt_at < not_attempted_since)
        ORDER BY due.last_attempt_at NULLS FIRST
        LIMIT least(greatest(batch_size, 1), 100)
        FOR UPDATE SKIP LOCKED
    )
    RETURNING f.id, f.listing_id, f.host_id, f.url
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.keep_bookings_within_channex_rules()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM app.lock_listing_calendar(NEW.listing_id);
    IF EXISTS (
        SELECT 1 FROM app.listing_channex_nights n
        WHERE n.listing_id = NEW.listing_id
          AND (
              (n.night = NEW.starts_on AND n.closed_to_arrival)
              OR (n.night = NEW.ends_on AND n.closed_to_departure)
              OR (n.night = NEW.starts_on AND n.max_stay > 0 AND NEW.ends_on - NEW.starts_on > n.max_stay)
          )
    ) THEN
        RAISE EXCEPTION 'the host does not take stays on those dates'
            USING ERRCODE = 'exclusion_violation', CONSTRAINT = 'bookings_keep_within_channex_rules';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.keep_bookings_within_channex_rules() FROM PUBLIC;

CREATE TRIGGER bookings_keep_within_channex_rules
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    EXECUTE FUNCTION app.keep_bookings_within_channex_rules();

-- +goose Down

DROP TRIGGER bookings_keep_within_channex_rules ON app.bookings;
DROP FUNCTION app.keep_bookings_within_channex_rules();
DROP FUNCTION app.channex_link(text);
DROP TABLE app.listing_channex_nights;
DROP TABLE app.listing_channex_links;
DELETE FROM app.listing_calendar_feeds WHERE source = 'channex';

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.claim_due_calendar_feeds(not_attempted_since timestamptz, batch_size integer)
RETURNS TABLE (id uuid, listing_id uuid, host_id uuid, url text)
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.listing_calendar_feeds f
    SET last_attempt_at = now()
    WHERE f.id IN (
        SELECT due.id FROM app.listing_calendar_feeds due
        WHERE due.last_attempt_at IS NULL OR due.last_attempt_at < not_attempted_since
        ORDER BY due.last_attempt_at NULLS FIRST
        LIMIT least(greatest(batch_size, 1), 100)
        FOR UPDATE SKIP LOCKED
    )
    RETURNING f.id, f.listing_id, f.host_id, f.url
$$;
-- +goose StatementEnd

ALTER TABLE app.listing_calendar_feeds DROP COLUMN source;
