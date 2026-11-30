-- +goose Up

ALTER TABLE app.listing_calendar_blocks ALTER COLUMN feed_id DROP NOT NULL;
ALTER TABLE app.listing_calendar_blocks ADD COLUMN created_at timestamptz NOT NULL DEFAULT now();

-- +goose StatementBegin
CREATE FUNCTION app.keep_host_blocks_off_bookings()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM app.lock_listing_calendar(NEW.listing_id);
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = NEW.listing_id
          AND b.status IN ('requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'a booking is already on those dates' USING ERRCODE = 'exclusion_violation';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks o
        WHERE o.listing_id = NEW.listing_id
          AND o.feed_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.keep_host_blocks_off_bookings() FROM PUBLIC;

CREATE TRIGGER listing_calendar_blocks_host_dates
    BEFORE INSERT ON app.listing_calendar_blocks
    FOR EACH ROW
    WHEN (NEW.feed_id IS NULL)
    EXECUTE FUNCTION app.keep_host_blocks_off_bookings();

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.keep_bookings_off_blocked_dates()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM app.lock_listing_calendar(NEW.listing_id);
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks b
        WHERE b.listing_id = NEW.listing_id
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'those dates are blocked' USING ERRCODE = 'exclusion_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.calendar_export(link_token text, earliest_checkout date)
RETURNS TABLE (booking_id uuid, starts_on date, ends_on date, created_at timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT held.id, held.starts_on, held.ends_on, held.created_at
    FROM app.listing_calendar_links k
    LEFT JOIN (
        SELECT b.id, b.listing_id, b.starts_on, b.ends_on, b.created_at
        FROM app.bookings b
        WHERE b.status IN ('requested', 'pending', 'confirmed')
        UNION ALL
        SELECT c.id, c.listing_id, c.starts_on, c.ends_on, c.created_at
        FROM app.listing_calendar_blocks c
        WHERE c.feed_id IS NULL
    ) held
      ON held.listing_id = k.listing_id
     AND held.ends_on >= earliest_checkout
    WHERE k.token = link_token
    ORDER BY held.starts_on
    LIMIT 1000
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.calendar_export(link_token text, earliest_checkout date)
RETURNS TABLE (booking_id uuid, starts_on date, ends_on date, created_at timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.starts_on, b.ends_on, b.created_at
    FROM app.listing_calendar_links k
    LEFT JOIN app.bookings b
      ON b.listing_id = k.listing_id
     AND b.status IN ('requested', 'pending', 'confirmed')
     AND b.ends_on >= earliest_checkout
    WHERE k.token = link_token
    ORDER BY b.starts_on
    LIMIT 1000
$$;
-- +goose StatementEnd

DROP TRIGGER listing_calendar_blocks_host_dates ON app.listing_calendar_blocks;
DROP FUNCTION app.keep_host_blocks_off_bookings();
DELETE FROM app.listing_calendar_blocks WHERE feed_id IS NULL;
ALTER TABLE app.listing_calendar_blocks DROP COLUMN created_at;
ALTER TABLE app.listing_calendar_blocks ALTER COLUMN feed_id SET NOT NULL;
