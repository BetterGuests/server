-- +goose Up
ALTER TABLE app.listings
    ADD COLUMN archived_at timestamptz,
    ADD COLUMN purged_at timestamptz,
    ADD CONSTRAINT listings_purged_needs_archive CHECK (purged_at IS NULL OR archived_at IS NOT NULL);

CREATE INDEX listings_host_active_idx ON app.listings (host_id, created_at DESC) WHERE archived_at IS NULL;
CREATE INDEX listings_awaiting_purge_idx ON app.listings (archived_at) WHERE archived_at IS NOT NULL AND purged_at IS NULL;

-- +goose StatementBegin
CREATE FUNCTION app.purge_archived_listings(grace_days integer, batch_size integer)
RETURNS integer
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    target record;
    purged integer := 0;
    grace interval := make_interval(days => greatest(grace_days, 1));
BEGIN
    FOR target IN
        SELECT l.id, l.host_id
        FROM app.listings l
        WHERE l.archived_at IS NOT NULL
          AND l.purged_at IS NULL
          AND l.archived_at <= now() - grace
          AND NOT EXISTS (
            SELECT 1 FROM app.bookings b
            WHERE b.listing_id = l.id
              AND (b.status IN ('requested', 'pending', 'confirmed') OR b.ends_on + grace > now())
          )
          AND NOT EXISTS (
            SELECT 1 FROM app.payment_disputes d
            JOIN app.bookings b ON b.id = d.booking_id
            WHERE b.listing_id = l.id
              AND (d.status NOT IN ('won', 'lost', 'warning_closed') OR d.last_event_at + grace > now())
          )
          AND NOT EXISTS (
            SELECT 1 FROM app.failed_refunds f
            JOIN app.bookings b ON b.id = f.booking_id
            WHERE b.listing_id = l.id AND f.resolved_at IS NULL
          )
          AND NOT EXISTS (
            SELECT 1 FROM app.booking_settlements s
            JOIN app.bookings b ON b.id = s.booking_id
            WHERE b.listing_id = l.id AND (s.status <> 'settled' OR s.refund_status IN ('pending', 'failed'))
          )
        ORDER BY l.archived_at, l.id
        LIMIT least(greatest(batch_size, 1), 100)
        FOR UPDATE OF l SKIP LOCKED
    LOOP
        INSERT INTO app.released_documents (id, host_id, object_key)
        SELECT p.id, target.host_id, p.object_key
        FROM app.listing_photos p
        WHERE p.listing_id = target.id AND length(p.object_key) <= 300 AND p.object_key !~ '^(/|https?:)'
        ON CONFLICT (id) DO NOTHING;

        INSERT INTO app.released_documents (id, host_id, object_key)
        SELECT gen_random_uuid(), target.host_id, regexp_replace(p.object_key, '\.sized\.jpg$', '.card.jpg')
        FROM app.listing_photos p
        WHERE p.listing_id = target.id AND length(p.object_key) <= 300 AND p.object_key ~ '\.sized\.jpg$';

        INSERT INTO app.released_documents (id, host_id, object_key)
        SELECT gen_random_uuid(), target.host_id, example.key
        FROM (
            SELECT jsonb_path_query(l.chore_plan, '$[*].chores[*].photo_key') #>> '{}' AS key
            FROM app.listings l
            WHERE l.id = target.id AND l.chore_plan IS NOT NULL
        ) example
        WHERE example.key LIKE 'chores/' || target.id::text || '/%' AND length(example.key) <= 300;

        DELETE FROM app.listing_photos WHERE listing_id = target.id;
        DELETE FROM app.listing_arrival_guides WHERE listing_id = target.id;
        DELETE FROM app.listing_auto_messages WHERE listing_id = target.id;
        DELETE FROM app.listing_calendar_blocks WHERE listing_id = target.id;
        DELETE FROM app.listing_calendar_feeds WHERE listing_id = target.id;
        DELETE FROM app.listing_calendar_links WHERE listing_id = target.id;

        UPDATE app.listings l
        SET description = 'This listing was removed.', summary = NULL, address_line1 = '', address_line2 = NULL,
            postal_code = NULL, place_id = NULL, chore_plan = NULL, host_avatar_url = NULL,
            latitude = round(l.latitude::numeric, 1), longitude = round(l.longitude::numeric, 1),
            purged_at = now(), updated_at = now()
        WHERE l.id = target.id;

        purged := purged + 1;
    END LOOP;
    RETURN purged;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.purge_archived_listings(integer, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.purge_archived_listings(integer, integer) TO __APP_ROLE__;

-- +goose Down
DROP FUNCTION app.purge_archived_listings(integer, integer);
DROP INDEX app.listings_awaiting_purge_idx;
DROP INDEX app.listings_host_active_idx;
ALTER TABLE app.listings
    DROP CONSTRAINT listings_purged_needs_archive,
    DROP COLUMN purged_at,
    DROP COLUMN archived_at;
