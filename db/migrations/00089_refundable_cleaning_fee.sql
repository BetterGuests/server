-- +goose Up

ALTER TABLE app.listings
    ADD COLUMN refundable_cleaning_fee_cents integer NOT NULL DEFAULT 0
        CONSTRAINT listings_refundable_cleaning_fee_range
            CHECK (refundable_cleaning_fee_cents = 0 OR refundable_cleaning_fee_cents BETWEEN 500 AND 100000);

ALTER TABLE app.listings
    ADD CONSTRAINT listings_cleaning_fee_needs_chore
        CHECK (
            refundable_cleaning_fee_cents = 0
            OR chore_plan IS NULL
            OR jsonb_path_exists(chore_plan, '$[*].chores[*].key')
        );

ALTER TABLE app.bookings
    ADD COLUMN cleaning_fee_cents integer NOT NULL DEFAULT 0
        CONSTRAINT bookings_cleaning_fee_range
            CHECK (cleaning_fee_cents BETWEEN 0 AND 100000);

-- +goose StatementBegin
CREATE FUNCTION app.lock_booking_cleaning_terms()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    SELECT l.refundable_cleaning_fee_cents, l.chore_plan INTO NEW.cleaning_fee_cents, NEW.chore_plan
    FROM app.listings l
    WHERE l.id = NEW.listing_id;
    NEW.cleaning_fee_cents := COALESCE(NEW.cleaning_fee_cents, 0);
    RETURN NEW;
END
$$;
-- +goose StatementEnd

CREATE TRIGGER bookings_lock_terms
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    EXECUTE FUNCTION app.lock_booking_cleaning_terms();

-- +goose StatementBegin
CREATE FUNCTION app.keep_booking_cleaning_fee()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    RAISE EXCEPTION 'the cleaning fee agreed at booking cannot change' USING ERRCODE = '42501';
END
$$;
-- +goose StatementEnd

CREATE TRIGGER bookings_keep_cleaning_fee
    BEFORE UPDATE ON app.bookings
    FOR EACH ROW
    WHEN (OLD.cleaning_fee_cents IS DISTINCT FROM NEW.cleaning_fee_cents)
    EXECUTE FUNCTION app.keep_booking_cleaning_fee();

-- +goose StatementBegin
CREATE FUNCTION app.require_payment_to_include_cleaning_fee()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.id = NEW.booking_id
          AND b.cleaning_fee_cents > 0
          AND NEW.amount_cents - NEW.guest_fee_cents
              <> b.nightly_price_cents * (b.ends_on - b.starts_on) + b.cleaning_fee_cents
    ) THEN
        RAISE EXCEPTION 'the payment does not match the price agreed at booking' USING ERRCODE = 'check_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

CREATE TRIGGER payments_include_cleaning_fee
    BEFORE INSERT OR UPDATE OF booking_id, amount_cents, guest_fee_cents ON app.payments
    FOR EACH ROW
    EXECUTE FUNCTION app.require_payment_to_include_cleaning_fee();

-- +goose StatementBegin
CREATE FUNCTION app.settlement_cleaning_fee(settling_booking_id uuid)
RETURNS integer
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.cleaning_fee_cents FROM app.bookings b WHERE b.id = settling_booking_id
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.settlement_cleaning_fee(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.settlement_cleaning_fee(uuid) TO __APP_ROLE__;

DROP FUNCTION app.email_booking(uuid, uuid);

-- +goose StatementBegin
CREATE FUNCTION app.email_booking(target_booking uuid, recipient uuid)
RETURNS TABLE (
    listing_id uuid,
    listing_title text,
    city text,
    region text,
    address_line1 text,
    address_line2 text,
    postal_code text,
    starts_on date,
    ends_on date,
    check_in_time text,
    check_out_time text,
    guest_name text,
    host_name text,
    is_host boolean,
    status text,
    nightly_price_cents integer,
    amount_cents integer,
    guest_fee_cents integer,
    currency text,
    conversation_id uuid,
    has_photo boolean,
    cleaning_fee_cents integer
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT l.id, l.title::text, COALESCE(l.city, '')::text, COALESCE(l.region, '')::text,
           CASE WHEN seen.address THEN COALESCE(l.address_line1, '')::text ELSE '' END,
           CASE WHEN seen.address THEN COALESCE(l.address_line2, '')::text ELSE '' END,
           CASE WHEN seen.address THEN COALESCE(l.postal_code, '')::text ELSE '' END,
           b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'),
           COALESCE((SELECT a.display_name FROM app.account_names a WHERE a.account_id = b.guest_id), '')::text,
           COALESCE(l.host_name, '')::text,
           l.host_id = recipient,
           b.status::text,
           COALESCE(b.nightly_price_cents, 0),
           COALESCE(p.amount_cents, 0),
           COALESCE(p.guest_fee_cents, 0),
           COALESCE(p.currency, '')::text,
           (SELECT c.id FROM app.conversations c WHERE c.listing_id = l.id AND c.guest_id = b.guest_id LIMIT 1),
           EXISTS (SELECT 1 FROM app.listing_photos f WHERE f.listing_id = l.id) AND l.status = 'published',
           b.cleaning_fee_cents
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.payments p ON p.booking_id = b.id
    CROSS JOIN LATERAL (
        SELECT l.host_id = recipient OR b.status IN ('confirmed', 'completed') AS address
    ) seen
    WHERE b.id = target_booking
      AND recipient IN (b.guest_id, l.host_id)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.email_booking(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.email_booking(uuid, uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.email_booking(uuid, uuid);

-- +goose StatementBegin
CREATE FUNCTION app.email_booking(target_booking uuid, recipient uuid)
RETURNS TABLE (
    listing_id uuid,
    listing_title text,
    city text,
    region text,
    address_line1 text,
    address_line2 text,
    postal_code text,
    starts_on date,
    ends_on date,
    check_in_time text,
    check_out_time text,
    guest_name text,
    host_name text,
    is_host boolean,
    status text,
    nightly_price_cents integer,
    amount_cents integer,
    guest_fee_cents integer,
    currency text,
    conversation_id uuid,
    has_photo boolean
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT l.id, l.title::text, COALESCE(l.city, '')::text, COALESCE(l.region, '')::text,
           CASE WHEN seen.address THEN COALESCE(l.address_line1, '')::text ELSE '' END,
           CASE WHEN seen.address THEN COALESCE(l.address_line2, '')::text ELSE '' END,
           CASE WHEN seen.address THEN COALESCE(l.postal_code, '')::text ELSE '' END,
           b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'),
           COALESCE((SELECT a.display_name FROM app.account_names a WHERE a.account_id = b.guest_id), '')::text,
           COALESCE(l.host_name, '')::text,
           l.host_id = recipient,
           b.status::text,
           COALESCE(b.nightly_price_cents, 0),
           COALESCE(p.amount_cents, 0),
           COALESCE(p.guest_fee_cents, 0),
           COALESCE(p.currency, '')::text,
           (SELECT c.id FROM app.conversations c WHERE c.listing_id = l.id AND c.guest_id = b.guest_id LIMIT 1),
           EXISTS (SELECT 1 FROM app.listing_photos f WHERE f.listing_id = l.id) AND l.status = 'published'
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.payments p ON p.booking_id = b.id
    CROSS JOIN LATERAL (
        SELECT l.host_id = recipient OR b.status IN ('confirmed', 'completed') AS address
    ) seen
    WHERE b.id = target_booking
      AND recipient IN (b.guest_id, l.host_id)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.email_booking(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.email_booking(uuid, uuid) TO __APP_ROLE__;

DROP FUNCTION app.settlement_cleaning_fee(uuid);
DROP TRIGGER payments_include_cleaning_fee ON app.payments;
DROP FUNCTION app.require_payment_to_include_cleaning_fee();
DROP TRIGGER bookings_keep_cleaning_fee ON app.bookings;
DROP FUNCTION app.keep_booking_cleaning_fee();
DROP TRIGGER bookings_lock_terms ON app.bookings;
DROP FUNCTION app.lock_booking_cleaning_terms();
ALTER TABLE app.bookings DROP COLUMN cleaning_fee_cents;
ALTER TABLE app.listings DROP CONSTRAINT listings_cleaning_fee_needs_chore;
ALTER TABLE app.listings DROP COLUMN refundable_cleaning_fee_cents;
