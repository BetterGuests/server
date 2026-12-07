-- +goose Up

GRANT DELETE ON app.oauth_clients TO __APP_ROLE__;

-- +goose Down

REVOKE DELETE ON app.oauth_clients FROM __APP_ROLE__;
