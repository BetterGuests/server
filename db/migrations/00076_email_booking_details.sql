-- +goose Up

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

-- +goose Down

DROP FUNCTION app.email_booking(uuid, uuid);
