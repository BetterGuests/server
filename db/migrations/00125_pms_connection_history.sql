-- +goose Up

ALTER TABLE app.host_pms_connections ADD COLUMN last_imported_at timestamptz;

CREATE POLICY host_pms_connections_update ON app.host_pms_connections
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_pms_connections_delete ON app.host_pms_connections
    FOR DELETE TO __APP_ROLE__ USING (host_id = app.current_user_id());

GRANT UPDATE (last_imported_at), DELETE ON app.host_pms_connections TO __APP_ROLE__;

-- +goose Down

REVOKE UPDATE (last_imported_at), DELETE ON app.host_pms_connections FROM __APP_ROLE__;
DROP POLICY host_pms_connections_delete ON app.host_pms_connections;
DROP POLICY host_pms_connections_update ON app.host_pms_connections;
ALTER TABLE app.host_pms_connections DROP COLUMN last_imported_at;
