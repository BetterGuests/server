-- +goose Up

CREATE TABLE app.host_pms_sign_ins (
    host_id           uuid        NOT NULL REFERENCES app.accounts (id),
    provider          text        NOT NULL CHECK (provider = 'hospitable'),
    sealed_tokens     text        NOT NULL CHECK (length(sealed_tokens) BETWEEN 1 AND 16384),
    access_expires_at timestamptz,
    generation        bigint      NOT NULL DEFAULT 1,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (host_id, provider)
);

CREATE TABLE app.listing_pms_properties (
    listing_id  uuid        PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    host_id     uuid        NOT NULL REFERENCES app.accounts (id),
    provider    text        NOT NULL CHECK (provider = 'hospitable'),
    property_id text        NOT NULL CHECK (length(property_id) BETWEEN 1 AND 200),
    linked_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE (host_id, provider, property_id)
);

ALTER TABLE app.host_pms_sign_ins ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_pms_sign_ins FORCE ROW LEVEL SECURITY;
ALTER TABLE app.listing_pms_properties ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_pms_properties FORCE ROW LEVEL SECURITY;

CREATE POLICY host_pms_sign_ins_select ON app.host_pms_sign_ins
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_pms_sign_ins_insert ON app.host_pms_sign_ins
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_pms_sign_ins_update ON app.host_pms_sign_ins
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());

CREATE POLICY listing_pms_properties_select ON app.listing_pms_properties
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY listing_pms_properties_insert ON app.listing_pms_properties
    FOR INSERT TO __APP_ROLE__ WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_pms_properties.listing_id AND l.host_id = app.current_user_id()
        )
    );
CREATE POLICY listing_pms_properties_migrator_select ON app.listing_pms_properties
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY host_pms_sign_ins_delete ON app.host_pms_sign_ins
    FOR DELETE TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY listing_pms_properties_delete ON app.listing_pms_properties
    FOR DELETE TO __APP_ROLE__ USING (host_id = app.current_user_id());

GRANT SELECT, INSERT, UPDATE, DELETE ON app.host_pms_sign_ins TO __APP_ROLE__;
GRANT SELECT, INSERT, DELETE ON app.listing_pms_properties TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.listing_pms_property(target_listing uuid)
RETURNS TABLE (host_id uuid, provider text, property_id text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.host_id, p.provider, p.property_id
    FROM app.listing_pms_properties p
    WHERE p.listing_id = target_listing
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.listing_pms_property(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.listing_pms_property(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.listing_open_for_booking(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = target
          AND l.status = 'published'
          AND NOT EXISTS (
              SELECT 1 FROM app.listing_suspensions s
              WHERE s.listing_id = l.id AND s.lifted_at IS NULL
          )
          AND NOT app.host_billing_on_hold(l.host_id)
          AND NOT app.is_banned(l.host_id)
          AND NOT app.account_is_deleted(l.host_id)
    )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.listing_open_for_booking(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.listing_open_for_booking(uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.listing_open_for_booking(uuid);
DROP FUNCTION app.listing_pms_property(uuid);
DROP TABLE app.listing_pms_properties;
DROP TABLE app.host_pms_sign_ins;
