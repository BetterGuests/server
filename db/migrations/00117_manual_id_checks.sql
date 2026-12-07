-- +goose Up

-- New Hampshire and Rhode Island law limits recording driver's licenses, so
-- the ID check asks residents for a passport (internal/identity/barcode_law.go).
-- A resident without one can ask for a manual check: a short live video call
-- where a team member looks at the license and records nothing about it. This
-- table holds only the request and who marked it verified; no ID data.
CREATE TABLE app.manual_id_checks (
    account_id   uuid PRIMARY KEY REFERENCES app.accounts(id),
    issuer       text NOT NULL CHECK (issuer IN ('NH', 'RI')),
    requested_at timestamptz NOT NULL DEFAULT now(),
    verified_by  uuid REFERENCES app.accounts(id),
    verified_at  timestamptz,
    CONSTRAINT manual_id_checks_verified_shape CHECK ((verified_by IS NULL) = (verified_at IS NULL))
);

CREATE INDEX manual_id_checks_verified_by_idx ON app.manual_id_checks (verified_by);
CREATE INDEX manual_id_checks_open_idx ON app.manual_id_checks (requested_at) WHERE verified_at IS NULL;

ALTER TABLE app.manual_id_checks ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.manual_id_checks FORCE ROW LEVEL SECURITY;

CREATE POLICY manual_id_checks_select ON app.manual_id_checks
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id() OR app.is_admin());

CREATE POLICY manual_id_checks_insert ON app.manual_id_checks
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND verified_by IS NULL AND verified_at IS NULL);

CREATE POLICY manual_id_checks_verify ON app.manual_id_checks
    FOR UPDATE TO __APP_ROLE__
    USING (app.is_admin() AND verified_at IS NULL)
    WITH CHECK (app.is_admin() AND verified_by = app.current_user_id());

GRANT SELECT, INSERT ON app.manual_id_checks TO __APP_ROLE__;
GRANT UPDATE (verified_by, verified_at) ON app.manual_id_checks TO __APP_ROLE__;

-- +goose Down

DROP TABLE app.manual_id_checks;
