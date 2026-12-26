-- +goose Up

CREATE TABLE app.stay_payouts (
    booking_id          uuid        PRIMARY KEY REFERENCES app.guest_payments (booking_id),
    host_id             uuid        NOT NULL REFERENCES app.accounts (id),
    amount_cents        integer     NOT NULL CHECK (amount_cents > 0),
    destination_account text        NOT NULL CHECK (length(destination_account) BETWEEN 1 AND 255),
    status              text        NOT NULL DEFAULT 'waiting' CHECK (
        status IN ('waiting', 'sending', 'sent', 'paid', 'failed')
    ),
    waiting_for         text        CHECK (
        waiting_for IN ('clearing', 'shortfall', 'refund', 'dispute', 'bank', 'stripe')
    ),
    due_at              timestamptz,
    payout_id           text        UNIQUE CHECK (length(payout_id) BETWEEN 1 AND 255),
    failed_payout_id    text        UNIQUE CHECK (length(failed_payout_id) BETWEEN 1 AND 255),
    failed_bank_id      text        CHECK (length(failed_bank_id) BETWEEN 1 AND 255),
    failure_code        text        CHECK (length(failure_code) <= 100),
    attempts            integer     NOT NULL DEFAULT 0,
    payout_key          text,
    key_made_at         timestamptz,
    key_spent           boolean     NOT NULL DEFAULT false,
    lease               uuid,
    leased_until        timestamptz,
    last_error          text        CHECK (length(last_error) <= 500),
    checked_at          timestamptz,
    sending_since       timestamptz,
    sent_at             timestamptz,
    paid_at             timestamptz,
    failed_at           timestamptz,
    created_at          timestamptz NOT NULL DEFAULT now(),
    CHECK ((lease IS NULL) = (leased_until IS NULL)),
    CHECK ((payout_key IS NULL) = (key_made_at IS NULL)),
    CHECK (status <> 'sending' OR (payout_key IS NOT NULL AND sending_since IS NOT NULL)),
    CHECK ((status IN ('sent', 'paid')) = (payout_id IS NOT NULL)),
    CHECK ((status IN ('sent', 'paid')) = (sent_at IS NOT NULL)),
    CHECK ((status = 'paid') = (paid_at IS NOT NULL)),
    CHECK (status <> 'failed' OR (failed_payout_id IS NOT NULL AND failed_at IS NOT NULL)),
    CHECK (waiting_for IS NULL OR status IN ('waiting', 'failed'))
);

CREATE INDEX stay_payouts_host_idx ON app.stay_payouts (host_id);
CREATE INDEX stay_payouts_check_idx ON app.stay_payouts (status, checked_at);

ALTER TABLE app.stay_payouts ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.stay_payouts FORCE ROW LEVEL SECURITY;

CREATE POLICY stay_payouts_select ON app.stay_payouts
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY stay_payouts_migrator_select ON app.stay_payouts
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY stay_payouts_migrator_insert ON app.stay_payouts
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY stay_payouts_migrator_update ON app.stay_payouts
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

GRANT SELECT ON app.stay_payouts TO __APP_ROLE__;

CREATE POLICY bookings_payout_lock ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (status = 'completed' AND pays_here)
    WITH CHECK (false);

INSERT INTO app.stay_payouts (booking_id, host_id, amount_cents, destination_account)
SELECT p.booking_id, p.host_id, p.amount_cents - p.fee_cents, p.destination_account
FROM app.guest_payments p
WHERE p.status = 'paid' AND p.amount_cents > p.fee_cents;

-- +goose StatementBegin
CREATE FUNCTION app.owe_the_host()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    INSERT INTO app.stay_payouts (booking_id, host_id, amount_cents, destination_account)
    SELECT NEW.booking_id, NEW.host_id, NEW.amount_cents - NEW.fee_cents, NEW.destination_account
    WHERE NEW.amount_cents > NEW.fee_cents
    ON CONFLICT (booking_id) DO NOTHING;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.owe_the_host() FROM PUBLIC;

CREATE TRIGGER guest_payments_owe_the_host
    AFTER INSERT OR UPDATE OF status ON app.guest_payments
    FOR EACH ROW
    WHEN (NEW.status = 'paid')
    EXECUTE FUNCTION app.owe_the_host();

-- +goose StatementBegin
CREATE FUNCTION app.stay_check_in_at(target_booking uuid)
RETURNS timestamptz
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.id = target_booking
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_check_in_at(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_check_in_at(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payout_due_at(target_booking uuid)
RETURNS timestamptz
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT coalesce(p.due_at, app.stay_check_in_at(p.booking_id) + interval '24 hours')
    FROM app.stay_payouts p
    WHERE p.booking_id = target_booking
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payout_due_at(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_payout_due_at(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payout_waits_for_refund(target_booking uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.status NOT IN ('confirmed', 'completed')
        OR p.full_refund_due_at IS NOT NULL
        OR EXISTS (SELECT 1 FROM app.stay_reports r WHERE r.booking_id = b.id AND r.refund_cents > 0)
    FROM app.bookings b
    JOIN app.guest_payments p ON p.booking_id = b.id
    WHERE b.id = target_booking
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payout_waits_for_refund(uuid) FROM PUBLIC;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payout_waits_for_dispute(target_booking uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.payment_disputes d
        WHERE d.booking_id = target_booking AND d.status NOT IN ('won', 'warning_closed')
    )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payout_waits_for_dispute(uuid) FROM PUBLIC;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payout_hold(target_booking uuid)
RETURNS text
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT coalesce((
        SELECT CASE
            WHEN y.status IS DISTINCT FROM 'paid' THEN 'payment'
            WHEN app.stay_payout_waits_for_refund(y.booking_id) IS DISTINCT FROM false THEN 'refund'
            WHEN app.stay_payout_waits_for_dispute(y.booking_id) IS DISTINCT FROM false THEN 'dispute'
            WHEN EXISTS (
                SELECT 1 FROM app.stay_reports r WHERE r.booking_id = y.booking_id AND r.status = 'open'
            ) OR EXISTS (
                SELECT 1 FROM app.user_reports u
                WHERE u.reporter_id = y.guest_id AND u.subject_id = y.host_id AND u.status = 'open'
            ) THEN 'report'
            WHEN app.is_banned(y.host_id) THEN 'ban'
            WHEN NOT EXISTS (
                SELECT 1 FROM app.host_stripe_accounts a
                WHERE a.host_id = y.host_id AND a.account_id = y.destination_account AND a.ready
            ) THEN 'account'
            ELSE ''
        END
        FROM app.guest_payments y
        WHERE y.booking_id = target_booking
    ), 'payment')
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payout_hold(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_payout_hold(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.tell_host_about_payout(target_booking uuid, event_name text, heading text, message text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.notifications (id, account_id, booking_id, kind, title, body)
    SELECT gen_random_uuid(), p.host_id, p.booking_id, event_name, left(heading, 120), left(message, 500)
    FROM app.stay_payouts p
    WHERE p.booking_id = target_booking AND NOT app.account_is_deleted(p.host_id)
    ON CONFLICT (account_id, booking_id, kind) DO UPDATE
    SET id = EXCLUDED.id, title = EXCLUDED.title, body = EXCLUDED.body, created_at = now(),
        read_at = NULL, emailed_at = NULL, email_attempts = 0
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.tell_host_about_payout(uuid, text, text, text) FROM PUBLIC;

-- +goose StatementBegin
CREATE FUNCTION app.claim_stay_payout(target_booking uuid, new_lease uuid)
RETURNS TABLE (
    outcome text,
    payout_status text,
    host_id uuid,
    destination_account text,
    payment_intent_id text,
    amount_cents integer,
    guest_paid_at timestamptz,
    is_due boolean,
    hold text,
    payout_id text,
    failed_payout_id text,
    failed_bank_id text,
    sending_too_long boolean
)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    taken boolean;
BEGIN
    SELECT p.status, p.host_id, p.destination_account, p.amount_cents, p.payout_id, p.failed_payout_id,
           p.failed_bank_id, coalesce(p.sending_since < clock_timestamp() - interval '10 minutes', false),
           coalesce(p.lease <> new_lease AND p.leased_until > clock_timestamp(), false)
    INTO payout_status, host_id, destination_account, amount_cents, payout_id, failed_payout_id,
         failed_bank_id, sending_too_long, taken
    FROM app.stay_payouts p
    WHERE p.booking_id = target_booking
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    SELECT y.payment_intent_id, y.paid_at INTO STRICT payment_intent_id, guest_paid_at
    FROM app.guest_payments y WHERE y.booking_id = target_booking;
    is_due := coalesce(app.stay_payout_due_at(target_booking) <= clock_timestamp(), false);
    hold := app.stay_payout_hold(target_booking);
    IF taken THEN
        outcome := 'busy';
    ELSE
        outcome := 'claimed';
        UPDATE app.stay_payouts p SET lease = new_lease, leased_until = clock_timestamp() + interval '90 seconds'
        WHERE p.booking_id = target_booking;
    END IF;
    RETURN NEXT;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_stay_payout(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_stay_payout(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.free_stay_payout(target_booking uuid, held_lease uuid, problem text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stay_payouts p
    SET lease = NULL, leased_until = NULL, checked_at = clock_timestamp(), last_error = left(nullif(problem, ''), 500)
    WHERE p.booking_id = target_booking AND p.lease = held_lease;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.free_stay_payout(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.free_stay_payout(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.begin_stay_payout(target_booking uuid, held_lease uuid, bank_now text)
RETURNS text
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    new_key text;
BEGIN
    PERFORM 1 FROM app.bookings b WHERE b.id = target_booking FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    PERFORM 1 FROM app.guest_payments y WHERE y.booking_id = target_booking FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    PERFORM 1 FROM app.accounts a
    WHERE a.id = (SELECT p.host_id FROM app.stay_payouts p WHERE p.booking_id = target_booking)
    FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;

    UPDATE app.stay_payouts p
    SET status = 'sending',
        attempts = p.attempts + fresh.steps,
        payout_key = CASE WHEN fresh.steps = 0 THEN p.payout_key
                          ELSE 'stay-payout-' || p.booking_id || '-' || (p.attempts + 1) END,
        key_made_at = CASE WHEN fresh.steps = 0 THEN p.key_made_at ELSE clock_timestamp() END,
        key_spent = false,
        sending_since = CASE WHEN p.status = 'sending' THEN p.sending_since ELSE clock_timestamp() END,
        waiting_for = NULL,
        leased_until = clock_timestamp() + interval '90 seconds'
    FROM (
        SELECT k.booking_id,
               CASE WHEN k.payout_key IS NOT NULL AND NOT k.key_spent
                         AND k.key_made_at > clock_timestamp() - interval '23 hours'
                    THEN 0 ELSE 1 END AS steps
        FROM app.stay_payouts k
        WHERE k.booking_id = target_booking
    ) fresh
    WHERE p.booking_id = fresh.booking_id
      AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('waiting', 'sending', 'failed')
      AND app.stay_payout_due_at(p.booking_id) <= clock_timestamp()
      AND app.stay_payout_hold(p.booking_id) = ''
      AND length(bank_now) > 0
      AND (p.failed_bank_id IS NULL OR p.failed_bank_id <> bank_now)
      AND (p.status <> 'failed' OR p.failed_bank_id IS NOT NULL)
    RETURNING p.payout_key INTO new_key;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    RETURN new_key;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.begin_stay_payout(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.begin_stay_payout(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.keep_stay_payout_waiting(target_booking uuid, held_lease uuid, reason text, refused boolean)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    waited_for text;
BEGIN
    SELECT p.waiting_for INTO waited_for FROM app.stay_payouts p WHERE p.booking_id = target_booking FOR UPDATE;
    UPDATE app.stay_payouts p
    SET status = CASE WHEN p.status = 'failed' THEN 'failed' ELSE 'waiting' END,
        waiting_for = nullif(reason, ''),
        key_spent = p.key_spent OR refused,
        leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('waiting', 'sending', 'failed');
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    IF reason = 'bank' AND waited_for IS DISTINCT FROM 'bank' THEN
        PERFORM app.tell_host_about_payout(
            target_booking, 'payout_setup_needed', 'Fix your bank details to get paid',
            app.format_cents(p.amount_cents) || ' from ' || l.title
                || ' is waiting. Add or update your bank details and we will send it.'
        )
        FROM app.stay_payouts p
        JOIN app.bookings b ON b.id = p.booking_id
        JOIN app.listings l ON l.id = b.listing_id
        WHERE p.booking_id = target_booking AND p.status = 'waiting';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.keep_stay_payout_waiting(uuid, uuid, text, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.keep_stay_payout_waiting(uuid, uuid, text, boolean) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_stay_payout_sent(target_booking uuid, held_lease uuid, new_payout text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stay_payouts p
    SET status = 'sent', payout_id = new_payout, sent_at = clock_timestamp(), waiting_for = NULL, key_spent = true,
        leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('waiting', 'sending', 'failed')
      AND p.failed_payout_id IS DISTINCT FROM new_payout;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    PERFORM app.tell_host_about_payout(
        target_booking, 'payout_sent', app.format_cents(p.amount_cents) || ' is on its way',
        'Your payout for ' || l.title || ' is heading to your bank.'
    )
    FROM app.stay_payouts p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE p.booking_id = target_booking;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_stay_payout_sent(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_stay_payout_sent(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_stay_payout_paid(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stay_payouts p
    SET status = 'paid', paid_at = clock_timestamp(), leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status = 'sent';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_stay_payout_paid(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_stay_payout_paid(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_stay_payout_failed(
    target_booking uuid,
    held_lease uuid,
    dead_payout text,
    refusing_bank text,
    new_failure_code text
)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stay_payouts p
    SET status = 'failed', payout_id = NULL, sent_at = NULL, paid_at = NULL, waiting_for = NULL, key_spent = true,
        failed_payout_id = dead_payout, failed_bank_id = nullif(refusing_bank, ''),
        failure_code = left(new_failure_code, 100), failed_at = clock_timestamp(),
        leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.failed_payout_id IS DISTINCT FROM dead_payout
      AND (p.payout_id IS NULL OR p.payout_id = dead_payout);
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the payout moved on' USING ERRCODE = 'BG002';
    END IF;
    PERFORM app.tell_host_about_payout(
        target_booking, 'payout_setup_needed', 'Fix your bank details to get paid',
        'Your bank did not accept ' || app.format_cents(p.amount_cents) || ' for ' || l.title
            || '. Update your bank details and we will send it again.'
    )
    FROM app.stay_payouts p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE p.booking_id = target_booking AND p.failed_bank_id IS NOT NULL;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_stay_payout_failed(uuid, uuid, text, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_stay_payout_failed(uuid, uuid, text, text, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payouts_due(batch_size integer)
RETURNS TABLE (due_booking uuid)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.stay_payouts p
    SET due_at = app.stay_check_in_at(p.booking_id) + interval '24 hours'
    WHERE p.due_at IS NULL AND app.stay_check_in_at(p.booking_id) <= now();

    RETURN QUERY
    SELECT p.booking_id
    FROM app.stay_payouts p
    WHERE (p.leased_until IS NULL OR p.leased_until < now())
      AND CASE p.status
          WHEN 'sending' THEN true
          WHEN 'waiting' THEN
              p.due_at <= now()
              AND (p.waiting_for IS NULL OR p.checked_at IS NULL OR p.checked_at < now() - interval '15 minutes')
              AND app.stay_payout_hold(p.booking_id) = ''
          WHEN 'failed' THEN
              p.failed_bank_id IS NOT NULL
              AND (p.checked_at IS NULL OR p.checked_at < now() - interval '15 minutes')
              AND app.stay_payout_hold(p.booking_id) = ''
          WHEN 'sent' THEN p.checked_at IS NULL OR p.checked_at < now() - interval '1 hour'
          WHEN 'paid' THEN
              p.paid_at > now() - interval '14 days'
              AND (p.checked_at IS NULL OR p.checked_at < now() - interval '1 day')
          ELSE false
      END
    ORDER BY p.status IN ('sent', 'paid'), p.checked_at NULLS FIRST, p.created_at
    LIMIT least(greatest(batch_size, 1), 500);
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payouts_due(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_payouts_due(integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.stay_payout_booking(stripe_payout text)
RETURNS uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.booking_id FROM app.stay_payouts p WHERE p.payout_id = stripe_payout
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.stay_payout_booking(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.stay_payout_booking(text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.tell_host_stripe_paused_them()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    INSERT INTO app.notifications (id, account_id, listing_id, kind, event_key, title, body)
    SELECT gen_random_uuid(), NEW.host_id, l.id, 'payout_setup_needed',
           'payout_setup_needed:account:' || to_char(now() AT TIME ZONE 'UTC', 'YYYY-MM-DD'),
           'Stripe paused your payouts',
           'Stripe needs something from you before we can pay you. Open your payments page to see what.'
    FROM app.listings l
    WHERE l.host_id = NEW.host_id AND NOT app.account_is_deleted(NEW.host_id)
    ORDER BY l.created_at
    LIMIT 1
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.tell_host_stripe_paused_them() FROM PUBLIC;

CREATE TRIGGER host_stripe_accounts_tell_when_paused
    AFTER UPDATE ON app.host_stripe_accounts
    FOR EACH ROW
    WHEN (OLD.ready AND NOT NEW.ready)
    EXECUTE FUNCTION app.tell_host_stripe_paused_them();

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.host_stripe_accounts_to_recheck(batch_size integer)
RETURNS TABLE (due_account text)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT a.account_id
    FROM app.host_stripe_accounts a
    WHERE a.account_id IS NOT NULL
      AND a.transfers_status <> 'closed'
      AND NOT app.account_is_deleted(a.host_id)
      AND (
          a.checked_at IS NULL
          OR a.checked_at < now() - CASE
              WHEN a.ready THEN interval '1 day'
              ELSE least(
                  greatest((now() - a.created_at) / 10, interval '10 minutes'),
                  interval '1 day'
              )
          END
      )
    ORDER BY random()
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.account_deletion_blockers()
RETURNS TABLE(reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT 'payment_open', p.booking_id, l.title
    FROM app.guest_payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE (
          p.guest_id = app.current_user_id()
          AND (p.is_open OR p.full_refund_due_at IS NOT NULL)
      )
      OR (
          p.host_id = app.current_user_id()
          AND b.shown_to_host
          AND p.full_refund_due_at IS NULL
          AND app.stay_check_in_at(b.id) <= now()
          AND (
              (p.is_open AND b.status IN ('confirmed', 'completed'))
              OR EXISTS (
                  SELECT 1 FROM app.stay_payouts y WHERE y.booking_id = p.booking_id AND y.status <> 'paid'
              )
          )
      )
    ORDER BY b.starts_on, b.id
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
DO $undo$
BEGIN
    LOCK TABLE app.stay_payouts IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT 1 FROM app.stay_payouts) THEN
        RAISE EXCEPTION 'hosts are owed or were sent payouts, so their records cannot be removed';
    END IF;

CREATE OR REPLACE FUNCTION app.account_deletion_blockers()
RETURNS TABLE(reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT 'payment_open', p.booking_id, l.title
    FROM app.guest_payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE (
          p.guest_id = app.current_user_id()
          OR (p.host_id = app.current_user_id() AND b.shown_to_host)
      )
      AND (p.is_open OR p.full_refund_due_at IS NOT NULL)
    ORDER BY b.starts_on, b.id
$$;

CREATE OR REPLACE FUNCTION app.host_stripe_accounts_to_recheck(batch_size integer)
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

DROP TRIGGER host_stripe_accounts_tell_when_paused ON app.host_stripe_accounts;
DROP TRIGGER guest_payments_owe_the_host ON app.guest_payments;
DROP POLICY bookings_payout_lock ON app.bookings;
DROP FUNCTION app.tell_host_stripe_paused_them();
DROP FUNCTION app.stay_payout_booking(text);
DROP FUNCTION app.stay_payouts_due(integer);
DROP FUNCTION app.record_stay_payout_failed(uuid, uuid, text, text, text);
DROP FUNCTION app.record_stay_payout_paid(uuid, uuid);
DROP FUNCTION app.record_stay_payout_sent(uuid, uuid, text);
DROP FUNCTION app.keep_stay_payout_waiting(uuid, uuid, text, boolean);
DROP FUNCTION app.begin_stay_payout(uuid, uuid, text);
DROP FUNCTION app.free_stay_payout(uuid, uuid, text);
DROP FUNCTION app.claim_stay_payout(uuid, uuid);
DROP FUNCTION app.tell_host_about_payout(uuid, text, text, text);
DROP FUNCTION app.stay_payout_hold(uuid);
DROP FUNCTION app.stay_payout_waits_for_dispute(uuid);
DROP FUNCTION app.stay_payout_waits_for_refund(uuid);
DROP FUNCTION app.stay_payout_due_at(uuid);
DROP FUNCTION app.stay_check_in_at(uuid);
DROP FUNCTION app.owe_the_host();
DROP TABLE app.stay_payouts;
END
$undo$;
-- +goose StatementEnd
