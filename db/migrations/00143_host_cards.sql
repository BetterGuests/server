-- +goose Up

CREATE TABLE app.host_cards (
    id                uuid PRIMARY KEY DEFAULT gen_random_uuid(),
    host_id           uuid        NOT NULL REFERENCES app.host_billing_accounts (host_id),
    payment_method_id text        NOT NULL,
    fingerprint       text,
    brand             text        NOT NULL DEFAULT '',
    last4             text        NOT NULL DEFAULT '',
    exp_month         integer     NOT NULL DEFAULT 0,
    exp_year          integer     NOT NULL DEFAULT 0,
    created_at        timestamptz NOT NULL DEFAULT now(),
    updated_at        timestamptz NOT NULL DEFAULT now(),
    UNIQUE (host_id, payment_method_id),
    UNIQUE (id, host_id)
);

CREATE TABLE app.listing_cards (
    listing_id uuid PRIMARY KEY REFERENCES app.listings (id),
    host_id    uuid        NOT NULL,
    card_id    uuid        NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    FOREIGN KEY (card_id, host_id) REFERENCES app.host_cards (id, host_id)
);

CREATE INDEX listing_cards_card_idx ON app.listing_cards (card_id, host_id);
CREATE INDEX listing_cards_host_idx ON app.listing_cards (host_id);

INSERT INTO app.host_cards (host_id, payment_method_id, brand, last4, exp_month, exp_year)
SELECT host_id, payment_method_id, coalesce(card_brand, ''), coalesce(card_last4, ''),
       coalesce(card_exp_month, 0), coalesce(card_exp_year, 0)
FROM app.host_billing_accounts
WHERE coalesce(payment_method_id, '') <> '';

ALTER TABLE app.host_cards ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.host_cards FORCE ROW LEVEL SECURITY;
ALTER TABLE app.listing_cards ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.listing_cards FORCE ROW LEVEL SECURITY;

CREATE POLICY host_cards_own ON app.host_cards
    FOR ALL TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY host_cards_migrator_select ON app.host_cards
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

CREATE POLICY listing_cards_own ON app.listing_cards
    FOR ALL TO __APP_ROLE__
    USING (host_id = app.current_user_id()) WITH CHECK (host_id = app.current_user_id());
CREATE POLICY listing_cards_migrator_select ON app.listing_cards
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

GRANT SELECT, INSERT, UPDATE, DELETE ON app.host_cards TO __APP_ROLE__;
GRANT SELECT, INSERT, UPDATE, DELETE ON app.listing_cards TO __APP_ROLE__;

-- +goose Down

DROP TABLE app.listing_cards;
DROP TABLE app.host_cards;
