-- +goose Up

DROP POLICY manual_id_checks_verify ON app.manual_id_checks;

CREATE POLICY manual_id_checks_verify ON app.manual_id_checks
    FOR UPDATE TO __APP_ROLE__
    USING (app.is_admin() AND verified_at IS NULL AND account_id <> app.current_user_id())
    WITH CHECK (app.is_admin() AND verified_by = app.current_user_id() AND account_id <> app.current_user_id());

-- +goose Down

DROP POLICY manual_id_checks_verify ON app.manual_id_checks;

CREATE POLICY manual_id_checks_verify ON app.manual_id_checks
    FOR UPDATE TO __APP_ROLE__
    USING (app.is_admin() AND verified_at IS NULL)
    WITH CHECK (app.is_admin() AND verified_by = app.current_user_id());
