-- +goose Up

CREATE TABLE app.feedback (
    id              uuid PRIMARY KEY,
    account_id      uuid NOT NULL REFERENCES app.accounts(id),
    sender_name     text NOT NULL CHECK (length(sender_name) BETWEEN 1 AND 200),
    kind            text NOT NULL CHECK (kind IN ('bug', 'idea')),
    step            text NOT NULL CHECK (step IN
        ('general', 'booking', 'host_approval', 'arrival', 'checkout', 'reviews', 'payout')),
    message         text NOT NULL CHECK (length(message) BETWEEN 1 AND 4000),
    platform        text NOT NULL CHECK (platform IN ('web', 'ios')),
    page            text NOT NULL DEFAULT '' CHECK (length(page) <= 300),
    screenshot      bytea CHECK (screenshot IS NULL OR octet_length(screenshot) BETWEEN 1 AND 2097152),
    screenshot_type text CHECK (screenshot_type IN ('image/jpeg', 'image/png')),
    resolved_by     uuid REFERENCES app.accounts(id),
    resolved_at     timestamptz,
    created_at      timestamptz NOT NULL DEFAULT now(),
    CONSTRAINT feedback_screenshot_shape CHECK ((screenshot IS NULL) = (screenshot_type IS NULL)),
    CONSTRAINT feedback_resolution_shape CHECK ((resolved_by IS NULL) = (resolved_at IS NULL))
);

CREATE INDEX feedback_account_id_idx ON app.feedback (account_id);
CREATE INDEX feedback_resolved_by_idx ON app.feedback (resolved_by);
CREATE INDEX feedback_open_idx ON app.feedback (created_at) WHERE resolved_at IS NULL;
CREATE INDEX feedback_resolved_at_idx ON app.feedback (resolved_at) WHERE resolved_at IS NOT NULL;

ALTER TABLE app.feedback ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.feedback FORCE ROW LEVEL SECURITY;

CREATE POLICY feedback_select ON app.feedback
    FOR SELECT TO __APP_ROLE__
    USING (app.is_admin());

CREATE POLICY feedback_insert ON app.feedback
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id() AND resolved_by IS NULL AND resolved_at IS NULL);

CREATE POLICY feedback_resolve ON app.feedback
    FOR UPDATE TO __APP_ROLE__
    USING (app.is_admin() AND resolved_at IS NULL)
    WITH CHECK (app.is_admin() AND resolved_by = app.current_user_id());

GRANT SELECT, INSERT ON app.feedback TO __APP_ROLE__;
GRANT UPDATE (resolved_by, resolved_at) ON app.feedback TO __APP_ROLE__;

-- +goose Down

DROP TABLE app.feedback;
