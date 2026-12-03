-- +goose Up
CREATE POLICY identity_sessions_withdraw ON app.identity_sessions
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id() AND state = 'manual_review')
    WITH CHECK (account_id = app.current_user_id() AND state = 'cancelled'
        AND decided_by IS NULL AND verification_id IS NULL);

-- +goose Down
DROP POLICY identity_sessions_withdraw ON app.identity_sessions;
