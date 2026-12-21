-- +goose Up

CREATE TABLE app.host_payment_merchants (
    host_id           uuid        PRIMARY KEY REFERENCES app.accounts (id),
    merchant_id       text        NOT NULL UNIQUE CHECK (length(merchant_id) BETWEEN 1 AND 200),
    onboarding_status text        NOT NULL DEFAULT '' CHECK (length(onboarding_status) <= 64),
    payment_status    text        NOT NULL DEFAULT '' CHECK (length(payment_status) <= 64),
    deactivated       boolean     NOT NULL DEFAULT false,
    last_event_at     timestamptz,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE app.listing_channel_properties (
    listing_id   uuid        PRIMARY KEY REFERENCES app.listings (id) ON DELETE CASCADE,
    host_id      uuid        NOT NULL REFERENCES app.accounts (id),
    property_id  text        NOT NULL UNIQUE CHECK (length(property_id) BETWEEN 1 AND 200),
    room_type_id text        NOT NULL CHECK (length(room_type_id) BETWEEN 1 AND 200),
    rate_plan_id text        NOT NULL CHECK (length(rate_plan_id) BETWEEN 1 AND 200),
    created_at   timestamptz NOT NULL DEFAULT now()
);

CREATE TABLE app.channel_booking_revisions (
    revision_id          text        PRIMARY KEY CHECK (length(revision_id) BETWEEN 1 AND 200),
    booking_id           text        NOT NULL CHECK (length(booking_id) BETWEEN 1 AND 200),
    listing_id           uuid        NOT NULL REFERENCES app.listings (id) ON DELETE CASCADE,
    host_id              uuid        NOT NULL REFERENCES app.accounts (id),
    status               text        NOT NULL CHECK (status IN ('new', 'modified', 'cancelled')),
    channel              text        NOT NULL DEFAULT '' CHECK (length(channel) <= 100),
    reservation_code     text        NOT NULL DEFAULT '' CHECK (length(reservation_code) <= 200),
    arrival_date         date        NOT NULL,
    departure_date       date        NOT NULL CHECK (departure_date > arrival_date),
    amount_cents         bigint      NOT NULL CHECK (amount_cents >= 0),
    currency             text        NOT NULL CHECK (length(currency) = 3),
    adults               integer     NOT NULL DEFAULT 0 CHECK (adults >= 0),
    children             integer     NOT NULL DEFAULT 0 CHECK (children >= 0),
    infants              integer     NOT NULL DEFAULT 0 CHECK (infants >= 0),
    received_at          timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX channel_booking_revisions_listing_idx
    ON app.channel_booking_revisions (listing_id, arrival_date);

CREATE INDEX channel_booking_revisions_host_idx
    ON app.channel_booking_revisions (host_id);

CREATE INDEX listing_channel_properties_host_idx
    ON app.listing_channel_properties (host_id);

CREATE TABLE app.host_pms_tokens (
    host_id      uuid        NOT NULL REFERENCES app.accounts (id),
    provider     text        NOT NULL CHECK (provider = 'hospitable'),
    sealed_token text        NOT NULL CHECK (length(sealed_token) BETWEEN 1 AND 16384),
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (host_id, provider)
);

ALTER TABLE app.host_payment_merchants ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_payment_merchants FORCE ROW LEVEL SECURITY;
ALTER TABLE app.listing_channel_properties ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_channel_properties FORCE ROW LEVEL SECURITY;
ALTER TABLE app.channel_booking_revisions ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.channel_booking_revisions FORCE ROW LEVEL SECURITY;
ALTER TABLE app.host_pms_tokens ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_pms_tokens FORCE ROW LEVEL SECURITY;

CREATE POLICY host_payment_merchants_select ON app.host_payment_merchants
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_payment_merchants_insert ON app.host_payment_merchants
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());

CREATE POLICY listing_channel_properties_select ON app.listing_channel_properties
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY listing_channel_properties_insert ON app.listing_channel_properties
    FOR INSERT TO __APP_ROLE__ WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_channel_properties.listing_id AND l.host_id = app.current_user_id()
        )
    );

CREATE POLICY channel_booking_revisions_select ON app.channel_booking_revisions
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());

CREATE POLICY host_pms_tokens_select ON app.host_pms_tokens
    FOR SELECT TO __APP_ROLE__ USING (host_id = app.current_user_id());
CREATE POLICY host_pms_tokens_insert ON app.host_pms_tokens
    FOR INSERT TO __APP_ROLE__ WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_pms_tokens_update ON app.host_pms_tokens
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_pms_tokens_delete ON app.host_pms_tokens
    FOR DELETE TO __APP_ROLE__ USING (host_id = app.current_user_id());

GRANT SELECT, INSERT ON app.host_payment_merchants TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.listing_channel_properties TO __APP_ROLE__;
GRANT SELECT ON app.channel_booking_revisions TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE, DELETE ON app.host_pms_tokens TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_payment_merchant_event(
    target_merchant text,
    new_onboarding_status text,
    new_payment_status text,
    now_deactivated boolean,
    sent_at timestamptz
)
RETURNS boolean
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH changed AS (
        UPDATE app.host_payment_merchants m SET
            onboarding_status = left(new_onboarding_status, 64),
            payment_status = left(new_payment_status, 64),
            deactivated = now_deactivated,
            last_event_at = sent_at,
            updated_at = now()
        WHERE m.merchant_id = target_merchant
          AND (m.last_event_at IS NULL OR m.last_event_at <= sent_at)
        RETURNING 1
    )
    SELECT EXISTS (SELECT 1 FROM changed)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_payment_merchant_event(text, text, text, boolean, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_payment_merchant_event(text, text, text, boolean, timestamptz) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_channel_booking_revision(
    target_property text,
    target_revision text,
    target_booking text,
    revision_status text,
    revision_channel text,
    revision_code text,
    revision_arrival date,
    revision_departure date,
    revision_amount_cents bigint,
    revision_currency text,
    revision_adults integer,
    revision_children integer,
    revision_infants integer
)
RETURNS boolean
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH added AS (
        INSERT INTO app.channel_booking_revisions (
            revision_id, booking_id, listing_id, host_id, status, channel, reservation_code,
            arrival_date, departure_date, amount_cents, currency, adults, children, infants
        )
        SELECT target_revision, target_booking, p.listing_id, p.host_id, revision_status,
            left(revision_channel, 100), left(revision_code, 200), revision_arrival,
            revision_departure, revision_amount_cents, upper(revision_currency),
            revision_adults, revision_children, revision_infants
        FROM app.listing_channel_properties p
        WHERE p.property_id = target_property
        ON CONFLICT (revision_id) DO NOTHING
        RETURNING 1
    )
    SELECT EXISTS (SELECT 1 FROM added)
        OR EXISTS (SELECT 1 FROM app.channel_booking_revisions r WHERE r.revision_id = target_revision)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.record_channel_booking_revision(text, text, text, text, text, text, date, date, bigint, text, integer, integer, integer);
DROP FUNCTION app.record_payment_merchant_event(text, text, text, boolean, timestamptz);
DROP TABLE app.host_pms_tokens;
DROP TABLE app.channel_booking_revisions;
DROP TABLE app.listing_channel_properties;
DROP TABLE app.host_payment_merchants;
