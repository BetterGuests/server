-- +goose Up

CREATE TABLE app.site_booking_emails (
    site_booking_id uuid        NOT NULL REFERENCES app.site_bookings (id) ON DELETE CASCADE,
    email           text        NOT NULL CHECK (length(email) BETWEEN 3 AND 320 AND email = lower(btrim(email))),
    sent_at         timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (site_booking_id, email)
);

CREATE INDEX site_booking_emails_sent_idx ON app.site_booking_emails (sent_at);

CREATE TABLE app.guest_booking_emails (
    guest_id        uuid        NOT NULL REFERENCES app.accounts (id),
    email           text        NOT NULL CHECK (length(email) BETWEEN 3 AND 320 AND email = lower(btrim(email))),
    site_booking_id uuid        NOT NULL REFERENCES app.site_bookings (id) ON DELETE CASCADE,
    PRIMARY KEY (guest_id, email)
);

CREATE INDEX guest_booking_emails_email_idx ON app.guest_booking_emails (email);
CREATE INDEX guest_booking_emails_site_booking_idx ON app.guest_booking_emails (site_booking_id);

ALTER TABLE app.site_booking_emails ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.site_booking_emails FORCE ROW LEVEL SECURITY;
ALTER TABLE app.guest_booking_emails ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.guest_booking_emails FORCE ROW LEVEL SECURITY;

CREATE POLICY site_booking_emails_nobody ON app.site_booking_emails
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY site_booking_emails_migrator ON app.site_booking_emails
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);
CREATE POLICY guest_booking_emails_nobody ON app.guest_booking_emails
    FOR SELECT TO __APP_ROLE__ USING (false);
CREATE POLICY guest_booking_emails_migrator ON app.guest_booking_emails
    FOR ALL TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

DROP FUNCTION app.open_site_booking(uuid, date, date, bigint);

-- +goose StatementBegin
CREATE FUNCTION app.open_site_booking(
    target_listing uuid, stay_starts date, stay_ends date, quoted_cleaning bigint, sent_email text
)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH opened AS (
        INSERT INTO app.site_bookings AS s (listing_id, host_id, guest_id, starts_on, ends_on, quoted_cleaning_cents)
        SELECT l.id, l.host_id, app.current_user_id(), stay_starts, stay_ends, quoted_cleaning
        FROM app.listings l
        WHERE l.id = target_listing AND l.host_id <> app.current_user_id()
        ON CONFLICT (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'asked', 'booked')
        DO UPDATE SET opened_at = now(),
            quoted_cleaning_cents = coalesce(quoted_cleaning, s.quoted_cleaning_cents)
        WHERE s.status = 'opened'
        RETURNING s.id
    )
    INSERT INTO app.site_booking_emails (site_booking_id, email)
    SELECT opened.id, lower(btrim(sent_email))
    FROM opened
    WHERE length(btrim(sent_email)) BETWEEN 3 AND 320
    ON CONFLICT (site_booking_id, email) DO UPDATE SET sent_at = now()
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.emails_for_site_booking(target uuid)
RETURNS TABLE (known_email text, from_before boolean)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT e.email, false
    FROM app.site_booking_emails e
    WHERE e.site_booking_id = target AND e.sent_at > now() - interval '30 days'
    UNION ALL
    SELECT g.email, true
    FROM app.site_bookings s
    JOIN app.guest_booking_emails g ON g.guest_id = s.guest_id
    JOIN app.site_bookings learned ON learned.id = g.site_booking_id AND learned.status <> 'denied'
    WHERE s.id = target
      AND NOT EXISTS (
          SELECT 1 FROM app.guest_booking_emails other
          WHERE other.email = g.email AND other.guest_id <> g.guest_id
      )
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.remember_guest_booking_email(target uuid, used_email text)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.guest_booking_emails AS g (guest_id, email, site_booking_id)
    SELECT s.guest_id, lower(btrim(used_email)), s.id
    FROM app.site_bookings s
    WHERE s.id = target AND s.status = 'booked' AND s.answered_at IS NOT NULL
      AND length(btrim(used_email)) BETWEEN 3 AND 320
      AND NOT app.account_is_deleted(s.guest_id)
    ON CONFLICT (guest_id, email) DO UPDATE SET site_booking_id = EXCLUDED.site_booking_id
    WHERE g.site_booking_id <> EXCLUDED.site_booking_id
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.forget_sent_booking_emails()
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    DELETE FROM app.site_booking_emails e WHERE e.sent_at <= now() - interval '30 days'
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.erase_booking_emails_of_deleted_account()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    DELETE FROM app.guest_booking_emails g WHERE g.guest_id = NEW.account_id;
    DELETE FROM app.site_booking_emails e
    USING app.site_bookings s
    WHERE s.id = e.site_booking_id AND s.guest_id = NEW.account_id;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

CREATE TRIGGER account_deletions_erase_booking_emails
    AFTER INSERT ON app.account_deletions
    FOR EACH ROW EXECUTE FUNCTION app.erase_booking_emails_of_deleted_account();

REVOKE ALL ON FUNCTION app.open_site_booking(uuid, date, date, bigint, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.emails_for_site_booking(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.remember_guest_booking_email(uuid, text) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.forget_sent_booking_emails() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.erase_booking_emails_of_deleted_account() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_site_booking(uuid, date, date, bigint, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.emails_for_site_booking(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.remember_guest_booking_email(uuid, text) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.forget_sent_booking_emails() TO __APP_ROLE__;

-- +goose Down

DROP TRIGGER account_deletions_erase_booking_emails ON app.account_deletions;
DROP FUNCTION app.erase_booking_emails_of_deleted_account();
DROP FUNCTION app.forget_sent_booking_emails();
DROP FUNCTION app.remember_guest_booking_email(uuid, text);
DROP FUNCTION app.emails_for_site_booking(uuid);
DROP FUNCTION app.open_site_booking(uuid, date, date, bigint, text);
DROP TABLE app.guest_booking_emails;
DROP TABLE app.site_booking_emails;

-- +goose StatementBegin
CREATE FUNCTION app.open_site_booking(target_listing uuid, stay_starts date, stay_ends date, quoted_cleaning bigint)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.site_bookings AS s (listing_id, host_id, guest_id, starts_on, ends_on, quoted_cleaning_cents)
    SELECT l.id, l.host_id, app.current_user_id(), stay_starts, stay_ends, quoted_cleaning
    FROM app.listings l
    WHERE l.id = target_listing AND l.host_id <> app.current_user_id()
    ON CONFLICT (guest_id, listing_id, starts_on, ends_on) WHERE status IN ('opened', 'asked', 'booked')
    DO UPDATE SET opened_at = now(),
        quoted_cleaning_cents = coalesce(quoted_cleaning, s.quoted_cleaning_cents)
    WHERE s.status = 'opened'
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.open_site_booking(uuid, date, date, bigint) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.open_site_booking(uuid, date, date, bigint) TO __APP_ROLE__;
