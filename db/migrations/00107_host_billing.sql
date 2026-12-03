-- +goose Up

CREATE TABLE app.host_billing_accounts (
    host_id            uuid PRIMARY KEY REFERENCES app.accounts (id),
    stripe_customer_id text        NOT NULL,
    payment_method_id  text,
    card_brand         text,
    card_last4         text,
    card_exp_month     integer,
    card_exp_year      integer,
    created_at         timestamptz NOT NULL DEFAULT now(),
    updated_at         timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE app.host_fee_charges (
    id                uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    booking_id        uuid        NOT NULL UNIQUE REFERENCES app.bookings (id),
    host_id           uuid        NOT NULL REFERENCES app.accounts (id),
    base_cents        integer     NOT NULL CHECK (base_cents >= 0),
    amount_cents      integer     NOT NULL CHECK (amount_cents >= 0),
    currency          text        NOT NULL,
    status            text        NOT NULL CHECK (status IN ('charged', 'failed', 'reversed')),
    payment_intent_id text,
    failure_reason    text,
    attempts          integer     NOT NULL DEFAULT 1,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX host_fee_charges_host_idx ON app.host_fee_charges (host_id, created_at DESC);
CREATE INDEX host_fee_charges_failed_idx ON app.host_fee_charges (updated_at) WHERE status = 'failed';

CREATE TABLE app.host_pms_connections (
    host_id      uuid        NOT NULL REFERENCES app.accounts (id),
    provider     text        NOT NULL,
    connected_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (host_id, provider)
);

ALTER TABLE app.host_billing_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_billing_accounts FORCE ROW LEVEL SECURITY;
ALTER TABLE app.host_fee_charges ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_fee_charges FORCE ROW LEVEL SECURITY;
ALTER TABLE app.host_pms_connections ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_pms_connections FORCE ROW LEVEL SECURITY;

CREATE POLICY host_billing_accounts_select ON app.host_billing_accounts
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_billing_accounts_insert ON app.host_billing_accounts
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_billing_accounts_update ON app.host_billing_accounts
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_billing_accounts_migrator_select ON app.host_billing_accounts
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY host_fee_charges_select ON app.host_fee_charges
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_fee_charges_insert ON app.host_fee_charges
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_fee_charges_update ON app.host_fee_charges
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_fee_charges_migrator_select ON app.host_fee_charges
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY host_pms_connections_select ON app.host_pms_connections
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_pms_connections_insert ON app.host_pms_connections
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_pms_connections_migrator_select ON app.host_pms_connections
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

GRANT SELECT, INSERT, UPDATE ON app.host_billing_accounts TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE ON app.host_fee_charges TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.host_pms_connections TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.host_billing_on_hold(target_host uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.host_fee_charges c
        WHERE c.host_id = target_host AND c.status = 'failed'
    )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.failed_host_fee_charges(batch_size integer, min_age_seconds integer, only_host uuid)
RETURNS TABLE (booking_id uuid, host_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT c.booking_id, c.host_id
    FROM app.host_fee_charges c
    WHERE c.status = 'failed'
      AND c.updated_at <= now() - make_interval(secs => min_age_seconds)
      AND (only_host IS NULL OR c.host_id = only_host)
    ORDER BY c.updated_at
    LIMIT batch_size
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.host_billing_on_hold(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.failed_host_fee_charges(integer, integer, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.host_billing_on_hold(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.failed_host_fee_charges(integer, integer, uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.failed_host_fee_charges(integer, integer, uuid);
DROP FUNCTION app.host_billing_on_hold(uuid);
DROP TABLE app.host_pms_connections;
DROP TABLE app.host_fee_charges;
DROP TABLE app.host_billing_accounts;
