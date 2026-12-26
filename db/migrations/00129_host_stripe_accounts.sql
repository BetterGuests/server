-- +goose Up

CREATE TABLE app.host_stripe_accounts (
    host_id            uuid        PRIMARY KEY REFERENCES app.accounts (id),
    creation_key       uuid        NOT NULL DEFAULT gen_random_uuid(),
    claimed_at         timestamptz,
    account_id         text        UNIQUE CHECK (length(account_id) BETWEEN 1 AND 255),
    transfers_status   text        NOT NULL DEFAULT '' CHECK (length(transfers_status) <= 64),
    payouts_status     text        NOT NULL DEFAULT '' CHECK (length(payouts_status) <= 64),
    details_needed     boolean     NOT NULL DEFAULT true,
    manual_payouts_set boolean     NOT NULL DEFAULT false,
    ready              boolean     NOT NULL GENERATED ALWAYS AS (
        account_id IS NOT NULL
        AND transfers_status = 'active'
        AND payouts_status = 'active'
        AND NOT details_needed
        AND manual_payouts_set
    ) STORED,
    checked_at         timestamptz,
    created_at         timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX host_stripe_accounts_recheck_idx ON app.host_stripe_accounts (checked_at)
    WHERE account_id IS NOT NULL AND NOT ready;

CREATE TABLE app.stripe_events (
    event_id    text        PRIMARY KEY CHECK (length(event_id) BETWEEN 1 AND 255),
    feed        text        NOT NULL CHECK (feed IN ('platform', 'connected', 'accounts')),
    event_type  text        NOT NULL CHECK (length(event_type) BETWEEN 1 AND 255),
    received_at timestamptz NOT NULL DEFAULT now(),
    handled_at  timestamptz
);

ALTER TABLE app.host_stripe_accounts ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_stripe_accounts FORCE ROW LEVEL SECURITY;
ALTER TABLE app.stripe_events ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.stripe_events FORCE ROW LEVEL SECURITY;

CREATE POLICY host_stripe_accounts_select ON app.host_stripe_accounts
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_stripe_accounts_migrator_select ON app.host_stripe_accounts
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY host_stripe_accounts_migrator_insert ON app.host_stripe_accounts
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY host_stripe_accounts_migrator_update ON app.host_stripe_accounts
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

CREATE POLICY stripe_events_nobody ON app.stripe_events
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY stripe_events_migrator_select ON app.stripe_events
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY stripe_events_migrator_insert ON app.stripe_events
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY stripe_events_migrator_update ON app.stripe_events
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

GRANT SELECT ON app.host_stripe_accounts TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.claim_host_stripe_account()
RETURNS TABLE (known_account text, request_key uuid, claimed boolean)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    host uuid := app.current_user_id();
BEGIN
    IF host IS NULL THEN
        RAISE EXCEPTION 'nobody is signed in' USING ERRCODE = '42501';
    END IF;
    INSERT INTO app.host_stripe_accounts (host_id) VALUES (host) ON CONFLICT (host_id) DO NOTHING;
    UPDATE app.host_stripe_accounts a SET claimed_at = now()
    WHERE a.host_id = host
      AND a.account_id IS NULL
      AND (a.claimed_at IS NULL OR a.claimed_at < now() - interval '1 minute');
    claimed := FOUND;
    SELECT a.account_id, a.creation_key INTO STRICT known_account, request_key
    FROM app.host_stripe_accounts a WHERE a.host_id = host;
    RETURN NEXT;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_host_stripe_account() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_host_stripe_account() TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.release_host_stripe_account(with_new_key boolean)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.host_stripe_accounts a
    SET claimed_at = NULL,
        creation_key = CASE WHEN with_new_key THEN gen_random_uuid() ELSE a.creation_key END
    WHERE a.host_id = app.current_user_id() AND a.account_id IS NULL;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no Stripe sign-up to release' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.release_host_stripe_account(boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.release_host_stripe_account(boolean) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.save_host_stripe_account(new_account text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.host_stripe_accounts a SET account_id = new_account, claimed_at = NULL
    WHERE a.host_id = app.current_user_id()
      AND (a.account_id IS NULL OR a.account_id = new_account);
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no Stripe sign-up to finish' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.save_host_stripe_account(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.save_host_stripe_account(text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.host_stripe_account_read_time(target_account text)
RETURNS timestamptz
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT clock_timestamp() FROM app.host_stripe_accounts a WHERE a.account_id = target_account
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.host_stripe_account_read_time(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.host_stripe_account_read_time(text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_host_stripe_account(
    target_account text,
    new_transfers_status text,
    new_payouts_status text,
    new_details_needed boolean,
    new_manual_payouts_set boolean,
    read_at timestamptz
)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.host_stripe_accounts a
    SET transfers_status = new_transfers_status,
        payouts_status = new_payouts_status,
        details_needed = new_details_needed,
        manual_payouts_set = coalesce(new_manual_payouts_set, a.manual_payouts_set),
        checked_at = read_at
    WHERE a.account_id = target_account AND (a.checked_at IS NULL OR a.checked_at <= read_at);
    IF NOT FOUND AND NOT EXISTS (
        SELECT 1 FROM app.host_stripe_accounts a
        WHERE a.account_id = target_account AND a.checked_at > read_at
    ) THEN
        RAISE EXCEPTION 'no host has that Stripe account' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_host_stripe_account(text, text, text, boolean, boolean, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_host_stripe_account(text, text, text, boolean, boolean, timestamptz) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.host_stripe_accounts_to_recheck(batch_size integer)
RETURNS TABLE (due_account text)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT a.account_id
    FROM app.host_stripe_accounts a
    WHERE a.account_id IS NOT NULL
      AND NOT a.ready
      AND a.transfers_status <> 'closed'
      AND NOT app.account_is_deleted(a.host_id)
      AND (
          a.checked_at IS NULL
          OR a.checked_at < now() - least(
              greatest((now() - a.created_at) / 10, interval '10 minutes'),
              interval '1 day'
          )
      )
    ORDER BY random()
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.host_stripe_accounts_to_recheck(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.host_stripe_accounts_to_recheck(integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.begin_stripe_event(new_event text, new_feed text, new_type text)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    still_open boolean;
BEGIN
    INSERT INTO app.stripe_events (event_id, feed, event_type) VALUES (new_event, new_feed, new_type)
    ON CONFLICT (event_id) DO NOTHING;
    SELECT e.handled_at IS NULL INTO STRICT still_open
    FROM app.stripe_events e WHERE e.event_id = new_event;
    RETURN still_open;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.begin_stripe_event(text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.begin_stripe_event(text, text, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.finish_stripe_event(done_event text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stripe_events e SET handled_at = coalesce(e.handled_at, now())
    WHERE e.event_id = done_event;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'that Stripe event was never saved' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.finish_stripe_event(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.finish_stripe_event(text) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
DO $undo$
BEGIN
    LOCK TABLE app.host_stripe_accounts IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT 1 FROM app.host_stripe_accounts) THEN
        RAISE EXCEPTION 'hosts have Stripe accounts, so their records cannot be removed';
    END IF;

DROP FUNCTION app.finish_stripe_event(text);
DROP FUNCTION app.begin_stripe_event(text, text, text);
DROP FUNCTION app.host_stripe_accounts_to_recheck(integer);
DROP FUNCTION app.record_host_stripe_account(text, text, text, boolean, boolean, timestamptz);
DROP FUNCTION app.host_stripe_account_read_time(text);
DROP FUNCTION app.save_host_stripe_account(text);
DROP FUNCTION app.release_host_stripe_account(boolean);
DROP FUNCTION app.claim_host_stripe_account();
DROP TABLE app.stripe_events;
DROP TABLE app.host_stripe_accounts;
END
$undo$;
-- +goose StatementEnd
