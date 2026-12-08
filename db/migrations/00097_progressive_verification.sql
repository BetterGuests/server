-- +goose Up

CREATE TABLE app.guest_agreements (
    account_id  uuid NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    version     text NOT NULL CHECK (version ~ '^[a-z0-9-]{1,40}$'),
    accepted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, version)
);

CREATE TABLE app.account_identifiers (
    account_id  uuid NOT NULL REFERENCES app.accounts(id) ON DELETE CASCADE,
    kind        text NOT NULL CHECK (kind IN ('phone', 'card')),
    value_hash  bytea NOT NULL CHECK (octet_length(value_hash) = 32),
    seen_at     timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, kind, value_hash)
);
CREATE INDEX account_identifiers_lookup_idx ON app.account_identifiers (kind, value_hash);

CREATE TABLE app.account_id_requirements (
    account_id  uuid PRIMARY KEY REFERENCES app.accounts(id) ON DELETE CASCADE,
    reason      text NOT NULL CHECK (length(reason) BETWEEN 1 AND 300),
    required_by uuid NOT NULL REFERENCES app.accounts(id),
    required_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX account_id_requirements_required_by_idx ON app.account_id_requirements (required_by);

CREATE TABLE app.account_link_clearances (
    account_id  uuid PRIMARY KEY REFERENCES app.accounts(id) ON DELETE CASCADE,
    reason      text NOT NULL CHECK (length(reason) BETWEEN 1 AND 300),
    cleared_by  uuid NOT NULL REFERENCES app.accounts(id),
    cleared_at  timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX account_link_clearances_cleared_by_idx ON app.account_link_clearances (cleared_by);

ALTER TABLE app.listings ADD COLUMN require_guest_id boolean NOT NULL DEFAULT false;

ALTER TABLE app.bookings ADD COLUMN verification_level text
    CHECK (verification_level IN ('basic', 'id_check'));

ALTER TABLE app.guest_agreements ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.guest_agreements FORCE ROW LEVEL SECURITY;
ALTER TABLE app.account_identifiers ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.account_identifiers FORCE ROW LEVEL SECURITY;
ALTER TABLE app.account_id_requirements ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.account_id_requirements FORCE ROW LEVEL SECURITY;
ALTER TABLE app.account_link_clearances ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.account_link_clearances FORCE ROW LEVEL SECURITY;

CREATE POLICY account_link_clearances_select ON app.account_link_clearances
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id() OR app.is_admin());
CREATE POLICY account_link_clearances_insert ON app.account_link_clearances
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (app.is_admin() AND cleared_by = app.current_user_id() AND account_id <> app.current_user_id());
CREATE POLICY account_link_clearances_delete ON app.account_link_clearances
    FOR DELETE TO __APP_ROLE__ USING (app.is_admin() AND account_id <> app.current_user_id());
CREATE POLICY account_link_clearances_migrator_select ON app.account_link_clearances
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
GRANT SELECT, INSERT, DELETE ON app.account_link_clearances TO __APP_ROLE__;

CREATE POLICY guest_agreements_select ON app.guest_agreements
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id() OR app.is_admin());
CREATE POLICY guest_agreements_insert ON app.guest_agreements
    FOR INSERT TO __APP_ROLE__ WITH CHECK (account_id = app.current_user_id());

CREATE POLICY account_identifiers_select ON app.account_identifiers
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id());
CREATE POLICY account_identifiers_insert ON app.account_identifiers
    FOR INSERT TO __APP_ROLE__ WITH CHECK (account_id = app.current_user_id());
CREATE POLICY account_identifiers_delete ON app.account_identifiers
    FOR DELETE TO __APP_ROLE__ USING (account_id = app.current_user_id());
CREATE POLICY account_identifiers_migrator_select ON app.account_identifiers
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY account_id_requirements_select ON app.account_id_requirements
    FOR SELECT TO __APP_ROLE__ USING (account_id = app.current_user_id() OR app.is_admin());
CREATE POLICY account_id_requirements_insert ON app.account_id_requirements
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (app.is_admin() AND required_by = app.current_user_id() AND account_id <> app.current_user_id());
CREATE POLICY account_id_requirements_delete ON app.account_id_requirements
    FOR DELETE TO __APP_ROLE__ USING (app.is_admin() AND account_id <> app.current_user_id());

GRANT SELECT, INSERT, DELETE ON app.guest_agreements TO __APP_ROLE__;
GRANT SELECT, INSERT, DELETE ON app.account_identifiers TO __APP_ROLE__;
GRANT SELECT, INSERT, DELETE ON app.account_id_requirements TO __APP_ROLE__;

CREATE POLICY bookings_insert_progressive ON app.bookings
    AS RESTRICTIVE FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        verification_level IS NULL
        OR (
            EXISTS (SELECT 1 FROM app.account_identifiers i
                    WHERE i.account_id = guest_id AND i.kind = 'phone')
            AND EXISTS (SELECT 1 FROM app.guest_agreements a WHERE a.account_id = guest_id)
            AND (verification_level = 'basic' OR EXISTS (
                SELECT 1 FROM app.identity_verifications v
                WHERE v.id = verification_id AND v.account_id = guest_id
                  AND v.status = 'completed' AND v.revoked_at IS NULL
                  AND (v.review_state IS NULL OR v.review_state = 'cleared')
                  AND COALESCE(v.last_event_at, v.updated_at) > now() - interval '365 days'))
        )
    );

-- +goose StatementBegin
CREATE FUNCTION app.identifier_overlap(target_account uuid)
RETURNS TABLE (shared boolean, banned boolean)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT
        EXISTS (SELECT 1 FROM app.account_identifiers mine
                JOIN app.account_identifiers other
                  ON other.kind = mine.kind AND other.value_hash = mine.value_hash
                 AND other.account_id <> mine.account_id
                WHERE mine.account_id = target_account),
        EXISTS (SELECT 1 FROM app.account_identifiers mine
                JOIN app.account_identifiers other
                  ON other.kind = mine.kind AND other.value_hash = mine.value_hash
                 AND other.account_id <> mine.account_id
                WHERE mine.account_id = target_account AND app.is_banned(other.account_id))
    WHERE (target_account = app.current_user_id() OR app.is_admin())
      AND NOT EXISTS (SELECT 1 FROM app.account_link_clearances c WHERE c.account_id = target_account)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.identifier_overlap(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.identifier_overlap(uuid) TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.identifier_overlap(uuid);
DROP POLICY bookings_insert_progressive ON app.bookings;
ALTER TABLE app.bookings DROP COLUMN verification_level;
ALTER TABLE app.listings DROP COLUMN require_guest_id;
DROP TABLE app.account_link_clearances;
DROP TABLE app.account_id_requirements;
DROP TABLE app.account_identifiers;
DROP TABLE app.guest_agreements;
