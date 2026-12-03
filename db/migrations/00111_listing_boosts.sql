-- +goose Up

CREATE TABLE app.listing_boosts (
    id                uuid PRIMARY KEY,
    listing_id        uuid        NOT NULL REFERENCES app.listings (id),
    host_id           uuid        NOT NULL REFERENCES app.accounts (id),
    tier              integer     NOT NULL CHECK (tier BETWEEN 1 AND 3),
    price_cents       integer     NOT NULL CHECK (price_cents > 0),
    currency          text        NOT NULL,
    status            text        NOT NULL CHECK (status IN ('active', 'ended')),
    auto_renew        boolean     NOT NULL DEFAULT true,
    starts_at         timestamptz NOT NULL,
    ends_at           timestamptz NOT NULL CHECK (ends_at > starts_at),
    payment_intent_id text,
    periods_paid      integer     NOT NULL DEFAULT 1 CHECK (periods_paid >= 1),
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

CREATE UNIQUE INDEX listing_boosts_one_active_idx ON app.listing_boosts (listing_id) WHERE status = 'active';
CREATE INDEX listing_boosts_listing_idx ON app.listing_boosts (listing_id, created_at DESC);
CREATE INDEX listing_boosts_host_idx ON app.listing_boosts (host_id, created_at DESC);
CREATE INDEX listing_boosts_due_idx ON app.listing_boosts (ends_at) WHERE status = 'active';

ALTER TABLE app.listing_boosts ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_boosts FORCE ROW LEVEL SECURITY;

CREATE POLICY listing_boosts_select ON app.listing_boosts
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY listing_boosts_insert ON app.listing_boosts
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY listing_boosts_update ON app.listing_boosts
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY listing_boosts_migrator_select ON app.listing_boosts
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

GRANT SELECT, INSERT, UPDATE ON app.listing_boosts TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.listing_boost_tier(target uuid)
RETURNS integer
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT coalesce(max(b.tier), 0)::integer
    FROM app.listing_boosts b
    WHERE b.listing_id = target AND b.status = 'active' AND b.ends_at > now()
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.due_listing_boosts(batch_size integer)
RETURNS TABLE (boost_id uuid, host_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.host_id
    FROM app.listing_boosts b
    WHERE b.status = 'active' AND b.ends_at <= now()
    ORDER BY b.ends_at
    LIMIT batch_size
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.listing_boost_tier(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.due_listing_boosts(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.listing_boost_tier(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.due_listing_boosts(integer) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.due_listing_boosts(integer);
DROP FUNCTION app.listing_boost_tier(uuid);
DROP TABLE app.listing_boosts;
