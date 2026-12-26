-- +goose Up

ALTER TABLE app.bookings
    ADD COLUMN pays_here boolean NOT NULL DEFAULT false,
    ADD COLUMN requested_at timestamptz;
ALTER TABLE app.bookings
    ADD COLUMN shown_to_host boolean NOT NULL
        GENERATED ALWAYS AS (NOT pays_here OR requested_at IS NOT NULL) STORED;

ALTER TABLE app.bookings
    DROP CONSTRAINT bookings_no_overlap,
    DROP CONSTRAINT bookings_status_check,
    ADD CONSTRAINT bookings_status_check
        CHECK (status IN ('awaiting_payment', 'requested', 'declined', 'pending', 'confirmed', 'cancelled', 'completed')),
    ADD CONSTRAINT bookings_no_overlap EXCLUDE USING gist (
        listing_id WITH =,
        daterange(starts_on, ends_on, '[)') WITH &&
    ) WHERE (status IN ('awaiting_payment', 'requested', 'pending', 'confirmed'));

DROP TRIGGER bookings_one_trip_at_a_time ON app.bookings;
CREATE TRIGGER bookings_one_trip_at_a_time
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    WHEN (NEW.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed'))
    EXECUTE FUNCTION app.refuse_overlapping_trip();

DROP TRIGGER bookings_keep_off_blocked_dates_insert ON app.bookings;
CREATE TRIGGER bookings_keep_off_blocked_dates_insert
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    WHEN (NEW.status IN ('awaiting_payment', 'requested', 'pending'))
    EXECUTE FUNCTION app.keep_bookings_off_blocked_dates();

ALTER TABLE app.bookings
    ADD CONSTRAINT bookings_requested_at_paid_only CHECK (requested_at IS NULL OR pays_here),
    ADD CONSTRAINT bookings_awaiting_payment_paid_only
        CHECK (status <> 'awaiting_payment' OR (pays_here AND requested_at IS NULL)),
    ADD CONSTRAINT bookings_paid_needs_a_hold
        CHECK (shown_to_host OR status IN ('awaiting_payment', 'cancelled'));

CREATE TABLE app.guest_payments (
    booking_id          uuid        PRIMARY KEY REFERENCES app.bookings (id),
    guest_id            uuid        NOT NULL REFERENCES app.accounts (id),
    host_id             uuid        NOT NULL REFERENCES app.accounts (id),
    amount_cents        integer     NOT NULL CHECK (amount_cents > 0),
    fee_cents           integer     NOT NULL,
    currency            text        NOT NULL DEFAULT 'usd' CHECK (currency = 'usd'),
    destination_account text        NOT NULL CHECK (length(destination_account) BETWEEN 1 AND 255),
    status              text        NOT NULL DEFAULT 'awaiting_card' CHECK (
        status IN ('awaiting_card', 'held', 'capturing', 'paid', 'releasing', 'released', 'failed')
    ),
    checkout_session_id text        UNIQUE CHECK (length(checkout_session_id) BETWEEN 1 AND 255),
    payment_intent_id   text        UNIQUE CHECK (length(payment_intent_id) BETWEEN 1 AND 255),
    charge_id           text        UNIQUE CHECK (length(charge_id) BETWEEN 1 AND 255),
    transfer_id         text        UNIQUE CHECK (length(transfer_id) BETWEEN 1 AND 255),
    lease               uuid,
    leased_until        timestamptz,
    capture_attempts    integer     NOT NULL DEFAULT 0,
    capture_key         text,
    release_attempts    integer     NOT NULL DEFAULT 0,
    last_error          text        CHECK (length(last_error) <= 500),
    full_refund_due_at  timestamptz,
    checked_at          timestamptz,
    held_at             timestamptz,
    charged_at          timestamptz,
    paid_at             timestamptz,
    ended_at            timestamptz,
    created_at          timestamptz NOT NULL DEFAULT now(),
    is_open             boolean     NOT NULL GENERATED ALWAYS AS (
        status IN ('awaiting_card', 'held', 'capturing', 'releasing')
        OR (status = 'paid' AND (transfer_id IS NULL OR charged_at IS NULL))
    ) STORED,
    CHECK (fee_cents BETWEEN 0 AND amount_cents),
    CHECK ((lease IS NULL) = (leased_until IS NULL)),
    CHECK (status IN ('awaiting_card', 'released') OR payment_intent_id IS NOT NULL),
    CHECK ((status = 'paid') = (paid_at IS NOT NULL)),
    CHECK (charged_at IS NULL OR status = 'paid'),
    CHECK ((status IN ('released', 'failed')) = (ended_at IS NOT NULL)),
    CHECK (full_refund_due_at IS NULL OR status = 'paid')
);

CREATE INDEX guest_payments_open_idx ON app.guest_payments (checked_at)
    WHERE is_open;
CREATE INDEX guest_payments_guest_idx ON app.guest_payments (guest_id);
CREATE INDEX guest_payments_host_idx ON app.guest_payments (host_id);

ALTER TABLE app.guest_payments ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.guest_payments FORCE ROW LEVEL SECURITY;

CREATE POLICY guest_payments_select ON app.guest_payments
    FOR SELECT TO __APP_ROLE__
    USING (
        guest_id = app.current_user_id()
        OR (
            host_id = app.current_user_id()
            AND EXISTS (SELECT 1 FROM app.bookings b WHERE b.id = booking_id AND b.shown_to_host)
        )
    );
CREATE POLICY guest_payments_migrator_select ON app.guest_payments
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY guest_payments_migrator_insert ON app.guest_payments
    FOR INSERT TO __MIGRATOR_ROLE__ WITH CHECK (true);
CREATE POLICY guest_payments_migrator_update ON app.guest_payments
    FOR UPDATE TO __MIGRATOR_ROLE__ USING (true) WITH CHECK (true);

GRANT SELECT ON app.guest_payments TO __APP_ROLE__;

CREATE POLICY bookings_hold_placed ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (status = 'awaiting_payment' AND pays_here)
    WITH CHECK (status = 'requested' AND pays_here AND requested_at IS NOT NULL);
CREATE POLICY bookings_checkout_ended ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (status = 'awaiting_payment' AND pays_here)
    WITH CHECK (status = 'cancelled' AND pays_here AND requested_at IS NULL);
CREATE POLICY bookings_payment_failed ON app.bookings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (status IN ('requested', 'confirmed') AND pays_here)
    WITH CHECK (
        status = 'cancelled'
        AND pays_here
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'payment_failed'
        )
    );
CREATE POLICY booking_cancellations_payment_failed ON app.booking_cancellations
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (cancelled_by = 'payment_failed' AND amount_cents = 0);

DROP POLICY bookings_insert ON app.bookings;
CREATE POLICY bookings_insert ON app.bookings
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id()
        AND (
            (status = 'requested' AND NOT pays_here)
            OR (status = 'awaiting_payment' AND pays_here)
        )
        AND requested_at IS NULL
        AND completed_at IS NULL
        AND decided_at IS NULL
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.status = 'published' AND l.host_id <> app.current_user_id()
        )
    );

DROP POLICY bookings_select ON app.bookings;
CREATE POLICY bookings_select ON app.bookings
    FOR SELECT TO __APP_ROLE__
    USING (
        guest_id = app.current_user_id()
        OR (shown_to_host AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        ))
    );

DROP POLICY listing_arrival_guides_select ON app.listing_arrival_guides;
CREATE POLICY listing_arrival_guides_select ON app.listing_arrival_guides
    FOR SELECT TO __APP_ROLE__
    USING (
        host_id = app.current_user_id()
        OR EXISTS (
            SELECT 1 FROM app.bookings b
            WHERE b.listing_id = listing_arrival_guides.listing_id
              AND b.guest_id = app.current_user_id()
              AND b.status = 'confirmed'
              AND current_date BETWEEN b.starts_on - 3 AND b.ends_on
              AND (NOT b.pays_here OR EXISTS (
                  SELECT 1 FROM app.guest_payments y WHERE y.booking_id = b.id AND y.status = 'paid'
              ))
        )
    );

DROP POLICY message_private_bodies_select ON app.message_private_bodies;
CREATE POLICY message_private_bodies_select ON app.message_private_bodies
    FOR SELECT TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.bookings b
        JOIN app.listings l ON l.id = b.listing_id
        WHERE b.id = message_private_bodies.booking_id
          AND (
              l.host_id = app.current_user_id()
              OR (
                  b.guest_id = app.current_user_id()
                  AND b.status = 'confirmed'
                  AND current_date BETWEEN b.starts_on - 3 AND b.ends_on
                  AND (NOT b.pays_here OR EXISTS (
                      SELECT 1 FROM app.guest_payments y WHERE y.booking_id = b.id AND y.status = 'paid'
                  ))
              )
          )
    ));

DROP POLICY bookings_cancel_by_team ON app.bookings;
CREATE POLICY bookings_cancel_by_team ON app.bookings
    FOR UPDATE TO __APP_ROLE__
    USING (
        app.is_admin()
        AND status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'team'
        )
    )
    WITH CHECK (
        app.is_admin()
        AND status = 'cancelled'
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'team'
        )
    );

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_cancelled_by_check,
    ADD CONSTRAINT booking_cancellations_cancelled_by_check
        CHECK (cancelled_by IN ('guest', 'host', 'expired', 'team', 'payment_failed'));

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.refuse_overlapping_trip()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.guest_id::text, 0));
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.guest_id = NEW.guest_id
          AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'guest already has a trip on these dates' USING ERRCODE = 'BG001';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.keep_booked_listings_published()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = OLD.id
          AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
          AND b.ends_on >= current_date
    ) THEN
        RAISE EXCEPTION 'listing has current or upcoming bookings' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.keep_host_blocks_off_bookings()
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
          AND b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'a booking is already on those dates' USING ERRCODE = 'exclusion_violation';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.listing_calendar_blocks o
        WHERE o.listing_id = NEW.listing_id
          AND o.feed_id IS NULL
          AND o.channel_booking_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.listing_booked_dates(target_listing_id uuid, earliest_checkout date, range_limit integer)
RETURNS TABLE(starts_on date, ends_on date)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT held.starts_on, held.ends_on
    FROM (
        SELECT b.starts_on, b.ends_on
        FROM app.bookings b
        WHERE b.listing_id = target_listing_id
          AND (
              b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
              OR EXISTS (
                  SELECT 1 FROM app.booking_cancellations x
                  WHERE x.booking_id = b.id AND x.cancelled_by = 'host'
              )
          )
        UNION
        SELECT c.starts_on, c.ends_on
        FROM app.listing_calendar_blocks c
        WHERE c.listing_id = target_listing_id
    ) held
    WHERE held.ends_on >= earliest_checkout
      AND EXISTS (
          SELECT 1 FROM app.listings l
          WHERE l.id = target_listing_id AND l.status = 'published'
      )
    ORDER BY held.starts_on
    LIMIT least(greatest(range_limit, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.channel_calendar(target_listing uuid)
RETURNS TABLE(nights date[], sellable boolean[], prices_cents integer[])
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH place AS MATERIALIZED (
        SELECT l.id, l.nightly_price_cents,
            (now() AT TIME ZONE l.time_zone)::date AS tonight,
            app.listing_open_for_booking(l.id) AND NOT EXISTS (
                SELECT 1 FROM app.listing_pms_properties m
                JOIN app.host_pms_connections h ON h.host_id = m.host_id AND h.provider = m.provider
                WHERE m.listing_id = l.id
            ) AS is_open
        FROM app.listings l
        WHERE l.id = target_listing
    ),
    taken AS MATERIALIZED (
        SELECT b.starts_on, b.ends_on
        FROM app.bookings b, place
        WHERE b.listing_id = place.id
          AND b.ends_on > place.tonight
          AND b.starts_on < place.tonight + 365
          AND (
              b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed')
              OR EXISTS (
                  SELECT 1 FROM app.booking_cancellations x
                  WHERE x.booking_id = b.id AND x.cancelled_by = 'host'
              )
          )
        UNION
        SELECT c.starts_on, c.ends_on
        FROM app.listing_calendar_blocks c, place
        WHERE c.listing_id = place.id
          AND c.ends_on > place.tonight
          AND c.starts_on < place.tonight + 365
    ),
    calendar AS (
        SELECT place.tonight + step AS night,
            coalesce(r.price_cents, place.nightly_price_cents) AS price_cents,
            place.is_open AND NOT EXISTS (
                SELECT 1 FROM taken t
                WHERE t.starts_on <= place.tonight + step AND t.ends_on > place.tonight + step
            ) AS is_free
        FROM place
        CROSS JOIN generate_series(0, 364) AS step
        LEFT JOIN app.listing_night_rates r
            ON r.listing_id = place.id AND r.night = place.tonight + step
    )
    SELECT array_agg(c.night ORDER BY c.night),
        array_agg(c.is_free AND c.price_cents IS NOT NULL ORDER BY c.night),
        array_agg(c.price_cents ORDER BY c.night)
    FROM calendar c
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.purge_archived_listings(grace_days integer, batch_size integer)
RETURNS integer
LANGUAGE plpgsql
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
              AND (b.status IN ('awaiting_payment', 'requested', 'pending', 'confirmed') OR b.ends_on + grace > now())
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

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.expired_booking_requests(batch_size integer)
RETURNS TABLE(booking_id uuid, guest_id uuid)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.guest_id
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.status = 'requested'
      AND (now() >= least(
          coalesce(b.requested_at, b.created_at) + interval '12 hours',
          greatest(
              (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone,
              coalesce(b.requested_at, b.created_at) + interval '1 hour'
          )
      )
      OR (b.pays_here AND (
          app.is_banned(b.guest_id)
          OR app.is_banned(l.host_id)
          OR EXISTS (
              SELECT 1 FROM app.listing_suspensions s
              WHERE s.listing_id = l.id AND s.lifted_at IS NULL AND s.paused_by IN ('team', 'ban')
          )
      )))
    ORDER BY b.created_at
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.stay_journey(after_booking_id uuid, batch_size integer)
RETURNS TABLE(booking_id uuid, listing_title text, status text, payment_status text, guest_id uuid, host_id uuid, guest_name text, starts_on date, ends_on date, check_in_time text, check_out_time text, time_zone text, completed_at timestamp with time zone, checked_in_at timestamp with time zone, checked_out_at timestamp with time zone, has_arrival_guide boolean, guest_reviewed boolean, host_reviewed boolean, guest_review_published boolean, host_review_published boolean, sent_notifications text[], posted_events text[], cancelled_by text, cancellation_refund_cents integer, report_status text, report_refund_cents integer)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, l.title, b.status, coalesce(p.status, ''), b.guest_id, l.host_id,
           coalesce(n.display_name, ''), b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
           b.completed_at, s.checked_in_at, s.checked_out_at,
           EXISTS (SELECT 1 FROM app.listing_arrival_guides a WHERE a.listing_id = l.id),
           r.id IS NOT NULL, g.id IS NOT NULL,
           r.published_at IS NOT NULL, g.published_at IS NOT NULL,
           ARRAY(SELECT x.kind || ':' || x.account_id::text FROM app.notifications x WHERE x.booking_id = b.id),
           ARRAY(SELECT m.event_kind FROM app.messages m WHERE m.booking_id = b.id AND m.event_kind IS NOT NULL),
           coalesce(c.cancelled_by, ''), coalesce(c.refund_cents, 0),
           coalesce(q.status, ''), coalesce(q.refund_cents, 0)
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.payments p ON p.booking_id = b.id
    LEFT JOIN app.account_names n ON n.account_id = b.guest_id
    LEFT JOIN app.booking_stays s ON s.booking_id = b.id
    LEFT JOIN app.listing_reviews r ON r.booking_id = b.id
    LEFT JOIN app.guest_reviews g ON g.booking_id = b.id
    LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id
    LEFT JOIN app.stay_reports q ON q.booking_id = b.id
    WHERE b.id > after_booking_id
      AND b.shown_to_host
      AND NOT EXISTS (
          SELECT 1 FROM app.guest_payments y
          WHERE y.booking_id = b.id AND b.status = 'confirmed' AND y.status <> 'paid'
      )
      AND (
          (b.status = 'completed' AND b.completed_at > now() - interval '21 days')
          OR (b.status <> 'completed' AND b.ends_on >= current_date - 1)
          OR (b.status = 'cancelled' AND c.cancelled_by = 'payment_failed' AND c.created_at > now() - interval '21 days')
      )
    ORDER BY b.id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.email_booking(target_booking uuid, recipient uuid)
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
        SELECT l.host_id = recipient OR (
            b.status IN ('confirmed', 'completed')
            AND (NOT b.pays_here OR EXISTS (
                SELECT 1 FROM app.guest_payments y WHERE y.booking_id = b.id AND y.status = 'paid'
            ))
        ) AS address
    ) seen
    WHERE b.id = target_booking
      AND recipient IN (b.guest_id, l.host_id)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.complete_finished_stays(batch_size integer)
RETURNS SETOF uuid
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH due AS (
        SELECT b.id,
               least(now(), (b.ends_on + l.check_out_time) AT TIME ZONE l.time_zone) AS finished_at
        FROM app.bookings b
        JOIN app.listings l ON l.id = b.listing_id
        WHERE b.status = 'confirmed'
          AND NOT EXISTS (
              SELECT 1 FROM app.guest_payments p
              WHERE p.booking_id = b.id AND p.status IN ('held', 'capturing')
          )
          AND (
              (b.ends_on + l.check_out_time) AT TIME ZONE l.time_zone <= now()
              OR EXISTS (
                  SELECT 1 FROM app.booking_stays s
                  WHERE s.booking_id = b.id
                    AND s.checked_out_at IS NOT NULL
                    AND (s.checked_out_at AT TIME ZONE l.time_zone)::date >= b.ends_on
              )
          )
        ORDER BY b.ends_on, b.id
        LIMIT least(greatest(batch_size, 1), 500)
    )
    UPDATE app.bookings b
    SET status = 'completed', completed_at = due.finished_at
    FROM due
    WHERE b.id = due.id AND b.status = 'confirmed'
    RETURNING b.id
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
          OR (p.host_id = app.current_user_id() AND b.shown_to_host)
      )
      AND (p.is_open OR p.full_refund_due_at IS NOT NULL)
    ORDER BY b.starts_on, b.id
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.paid_place_host(target_listing uuid)
RETURNS uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT l.host_id
    FROM app.listings l
    JOIN app.host_stripe_accounts a ON a.host_id = l.host_id AND a.ready
    WHERE l.id = target_listing
      AND upper(l.country_code) = 'US'
      AND upper(l.currency) = 'USD'
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.paid_place_host(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.paid_place_host(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.start_guest_payment(target_booking uuid, new_fee_cents integer, new_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    INSERT INTO app.guest_payments
        (booking_id, guest_id, host_id, amount_cents, fee_cents, destination_account, lease, leased_until)
    SELECT b.id, b.guest_id, l.host_id, b.stay_cents, new_fee_cents, a.account_id, new_lease,
           clock_timestamp() + interval '90 seconds'
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    JOIN app.host_stripe_accounts a ON a.host_id = l.host_id AND a.ready
    WHERE b.id = target_booking
      AND b.guest_id = app.current_user_id()
      AND b.status = 'awaiting_payment'
      AND b.stay_cents IS NOT NULL
      AND app.paid_place_host(l.id) IS NOT NULL;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'this booking cannot take a payment' USING ERRCODE = 'no_data_found';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.start_guest_payment(uuid, integer, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.start_guest_payment(uuid, integer, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.claim_guest_payment(target_booking uuid, new_lease uuid)
RETURNS TABLE (outcome text, booking_status text, payment_status text, checkout_session_id text, payment_intent_id text, out_of_time boolean, guest_id uuid, host_id uuid)
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    closed boolean;
    taken boolean;
BEGIN
    SELECT p.status, p.checkout_session_id, p.payment_intent_id,
           CASE WHEN p.status = 'paid' THEN p.paid_at < clock_timestamp() - interval '1 hour'
                ELSE p.created_at < clock_timestamp() - interval '35 minutes' END,
           p.guest_id, p.host_id, NOT p.is_open,
           coalesce(p.lease <> new_lease AND p.leased_until > clock_timestamp(), false)
    INTO payment_status, checkout_session_id, payment_intent_id, out_of_time, guest_id, host_id, closed, taken
    FROM app.guest_payments p
    WHERE p.booking_id = target_booking
    FOR UPDATE;
    IF NOT FOUND THEN
        RETURN;
    END IF;
    SELECT b.status INTO STRICT booking_status FROM app.bookings b WHERE b.id = target_booking;
    IF closed THEN
        outcome := 'closed';
    ELSIF taken THEN
        outcome := 'busy';
    ELSE
        outcome := 'claimed';
        UPDATE app.guest_payments p SET lease = new_lease, leased_until = clock_timestamp() + interval '90 seconds'
        WHERE p.booking_id = target_booking;
    END IF;
    RETURN NEXT;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.claim_guest_payment(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.claim_guest_payment(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.free_guest_payment(target_booking uuid, held_lease uuid, problem text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.guest_payments p
    SET lease = NULL, leased_until = NULL, checked_at = clock_timestamp(), last_error = left(nullif(problem, ''), 500)
    WHERE p.booking_id = target_booking AND p.lease = held_lease;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.free_guest_payment(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.free_guest_payment(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.save_guest_checkout(target_booking uuid, held_lease uuid, new_session text)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.guest_payments p SET checkout_session_id = new_session, leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status = 'awaiting_card'
      AND (p.checkout_session_id IS NULL OR p.checkout_session_id = new_session);
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.save_guest_checkout(uuid, uuid, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.save_guest_checkout(uuid, uuid, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_guest_hold(target_booking uuid, held_lease uuid, new_intent text, new_charge text)
RETURNS text
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    allowed boolean;
    booking_status text;
BEGIN
    UPDATE app.guest_payments p
    SET status = 'held', payment_intent_id = new_intent, charge_id = nullif(new_charge, ''),
        held_at = clock_timestamp(), leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status = 'awaiting_card';
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;

    PERFORM 1 FROM app.bookings b WHERE b.id = target_booking AND b.status = 'awaiting_payment' FOR UPDATE;
    IF FOUND THEN
        SELECT NOT (
            app.is_banned(b.guest_id) OR app.is_banned(l.host_id)
            OR app.account_is_deleted(b.guest_id) OR app.account_is_deleted(l.host_id)
            OR EXISTS (SELECT 1 FROM app.listing_suspensions s WHERE s.listing_id = l.id AND s.lifted_at IS NULL)
        ) INTO STRICT allowed
        FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
        WHERE b.id = target_booking;
        UPDATE app.bookings b
        SET status = CASE WHEN allowed THEN 'requested' ELSE 'cancelled' END,
            requested_at = CASE WHEN allowed THEN clock_timestamp() END
        WHERE b.id = target_booking AND b.status = 'awaiting_payment';
        IF NOT FOUND THEN
            RAISE EXCEPTION 'the booking moved on' USING ERRCODE = 'BG002';
        END IF;
    END IF;
    SELECT b.status INTO STRICT booking_status FROM app.bookings b WHERE b.id = target_booking;
    RETURN booking_status;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_guest_hold(uuid, uuid, text, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_guest_hold(uuid, uuid, text, text) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.begin_guest_capture(target_booking uuid, held_lease uuid)
RETURNS text
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    new_key text;
BEGIN
    UPDATE app.guest_payments p
    SET status = 'capturing', capture_attempts = p.capture_attempts + 1,
        capture_key = 'guest-capture-' || p.booking_id || '-' || (p.capture_attempts + 1),
        leased_until = clock_timestamp() + interval '90 seconds'
    FROM (
        SELECT b.id FROM app.bookings b
        WHERE b.id = target_booking AND b.status = 'confirmed' AND b.pays_here
        FOR UPDATE
    ) approved
    WHERE approved.id = p.booking_id
      AND p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('held', 'capturing')
    RETURNING p.capture_key INTO new_key;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    RETURN new_key;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.begin_guest_capture(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.begin_guest_capture(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_guest_charge(target_booking uuid, held_lease uuid, new_charge text, new_transfer text, charge_time timestamptz)
RETURNS boolean
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    is_over boolean;
    guest_cancelled_at timestamptz;
    refund_due boolean;
BEGIN
    PERFORM 1 FROM app.bookings b WHERE b.id = target_booking AND b.status = 'confirmed' FOR UPDATE;
    SELECT b.status IN ('cancelled', 'declined'), c.created_at INTO STRICT is_over, guest_cancelled_at
    FROM app.bookings b
    LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id AND c.cancelled_by = 'guest'
    WHERE b.id = target_booking;
    UPDATE app.guest_payments p
    SET status = 'paid', charge_id = coalesce(nullif(new_charge, ''), p.charge_id),
        transfer_id = coalesce(p.transfer_id, nullif(new_transfer, '')),
        charged_at = coalesce(p.charged_at, charge_time),
        paid_at = coalesce(p.paid_at, clock_timestamp()),
        full_refund_due_at = coalesce(
            p.full_refund_due_at,
            CASE
                WHEN is_over AND (
                    guest_cancelled_at IS NULL
                    OR coalesce(p.charged_at, charge_time) >= date_trunc('second', guest_cancelled_at)
                ) THEN clock_timestamp()
            END
        ),
        leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('capturing', 'releasing', 'paid')
    RETURNING p.full_refund_due_at IS NOT NULL INTO refund_due;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    RETURN refund_due;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_guest_charge(uuid, uuid, text, text, timestamptz) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_guest_charge(uuid, uuid, text, text, timestamptz) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.begin_guest_release(target_booking uuid, held_lease uuid)
RETURNS text
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    new_key text;
BEGIN
    UPDATE app.guest_payments p
    SET status = 'releasing', release_attempts = p.release_attempts + 1, leased_until = clock_timestamp() + interval '90 seconds'
    FROM app.bookings b
    WHERE b.id = p.booking_id AND b.status IN ('declined', 'cancelled')
      AND p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('held', 'capturing', 'releasing')
    RETURNING 'guest-release-' || p.booking_id || '-' || p.release_attempts INTO new_key;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    RETURN new_key;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.begin_guest_release(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.begin_guest_release(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.finish_guest_release(target_booking uuid, held_lease uuid)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    UPDATE app.guest_payments p SET status = 'released', ended_at = clock_timestamp(), leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('awaiting_card', 'releasing');
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    UPDATE app.bookings b SET status = 'cancelled'
    WHERE b.id = target_booking AND b.status = 'awaiting_payment';
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.finish_guest_release(uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.finish_guest_release(uuid, uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.fail_guest_payment(target_booking uuid, held_lease uuid, hold_is_gone boolean)
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM 1 FROM app.bookings b
    WHERE b.id = target_booking AND b.pays_here AND b.status IN ('requested', 'confirmed') FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    UPDATE app.guest_payments p
    SET status = CASE WHEN hold_is_gone AND p.status = 'capturing' THEN 'failed' ELSE 'releasing' END,
        ended_at = CASE WHEN hold_is_gone AND p.status = 'capturing' THEN clock_timestamp() END,
        leased_until = clock_timestamp() + interval '90 seconds'
    WHERE p.booking_id = target_booking AND p.lease = held_lease AND p.leased_until > clock_timestamp()
      AND p.status IN ('held', 'capturing');
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
    INSERT INTO app.booking_cancellations
        (booking_id, guest_id, host_id, listing_id, cancelled_by, amount_cents, refund_cents, refund_status)
    SELECT b.id, b.guest_id, l.host_id, l.id, 'payment_failed', 0, 0, 'none'
    FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
    WHERE b.id = target_booking;
    UPDATE app.bookings b SET status = 'cancelled' WHERE b.id = target_booking;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'the guest payment moved on' USING ERRCODE = 'BG002';
    END IF;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.fail_guest_payment(uuid, uuid, boolean) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.fail_guest_payment(uuid, uuid, boolean) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.guest_payments_due(batch_size integer)
RETURNS TABLE (due_booking uuid)
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.booking_id
    FROM app.guest_payments p
    JOIN app.bookings b ON b.id = p.booking_id
    WHERE p.is_open
      AND (p.leased_until IS NULL OR p.leased_until < now())
      AND NOT (
          p.status = 'held' AND b.status = 'requested'
          AND p.checked_at IS NOT NULL AND p.checked_at > now() - interval '1 hour'
      )
    ORDER BY p.checked_at NULLS FIRST, p.created_at
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.guest_payments_due(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.guest_payments_due(integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.guest_payment_booking(stripe_object text)
RETURNS uuid
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.booking_id FROM app.guest_payments p
    WHERE p.checkout_session_id = stripe_object OR p.payment_intent_id = stripe_object
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.guest_payment_booking(text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.guest_payment_booking(text) TO __APP_ROLE__;

-- +goose Down

-- +goose StatementBegin
DO $undo$
BEGIN
    LOCK TABLE app.guest_payments IN ACCESS EXCLUSIVE MODE;
    IF EXISTS (SELECT 1 FROM app.guest_payments WHERE status NOT IN ('released', 'failed')) THEN
        RAISE EXCEPTION 'guest payments are still live, so their records cannot be removed';
    END IF;

DROP FUNCTION app.guest_payment_booking(text);
DROP FUNCTION app.guest_payments_due(integer);
DROP FUNCTION app.fail_guest_payment(uuid, uuid, boolean);
DROP FUNCTION app.finish_guest_release(uuid, uuid);
DROP FUNCTION app.begin_guest_release(uuid, uuid);
DROP FUNCTION app.record_guest_charge(uuid, uuid, text, text, timestamptz);
DROP FUNCTION app.begin_guest_capture(uuid, uuid);
DROP FUNCTION app.record_guest_hold(uuid, uuid, text, text);
DROP FUNCTION app.save_guest_checkout(uuid, uuid, text);
DROP FUNCTION app.free_guest_payment(uuid, uuid, text);
DROP FUNCTION app.claim_guest_payment(uuid, uuid);
DROP FUNCTION app.start_guest_payment(uuid, integer, uuid);
DROP FUNCTION app.paid_place_host(uuid);

CREATE OR REPLACE FUNCTION app.refuse_overlapping_trip()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended(NEW.guest_id::text, 0));
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.guest_id = NEW.guest_id
          AND b.status IN ('requested', 'pending', 'confirmed')
          AND daterange(b.starts_on, b.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'guest already has a trip on these dates' USING ERRCODE = 'BG001';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION app.keep_booked_listings_published()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = OLD.id
          AND b.status IN ('requested', 'pending', 'confirmed')
          AND b.ends_on >= current_date
    ) THEN
        RAISE EXCEPTION 'listing has current or upcoming bookings' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION app.keep_host_blocks_off_bookings()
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
          AND o.channel_booking_id IS NULL
          AND daterange(o.starts_on, o.ends_on, '[)') && daterange(NEW.starts_on, NEW.ends_on, '[)')
    ) THEN
        RAISE EXCEPTION 'you already blocked some of those dates' USING ERRCODE = 'unique_violation';
    END IF;
    RETURN NEW;
END
$$;

CREATE OR REPLACE FUNCTION app.listing_booked_dates(target_listing_id uuid, earliest_checkout date, range_limit integer)
RETURNS TABLE(starts_on date, ends_on date)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT held.starts_on, held.ends_on
    FROM (
        SELECT b.starts_on, b.ends_on
        FROM app.bookings b
        WHERE b.listing_id = target_listing_id
          AND (
              b.status IN ('requested', 'pending', 'confirmed')
              OR EXISTS (
                  SELECT 1 FROM app.booking_cancellations x
                  WHERE x.booking_id = b.id AND x.cancelled_by = 'host'
              )
          )
        UNION
        SELECT c.starts_on, c.ends_on
        FROM app.listing_calendar_blocks c
        WHERE c.listing_id = target_listing_id
    ) held
    WHERE held.ends_on >= earliest_checkout
      AND EXISTS (
          SELECT 1 FROM app.listings l
          WHERE l.id = target_listing_id AND l.status = 'published'
      )
    ORDER BY held.starts_on
    LIMIT least(greatest(range_limit, 1), 500)
$$;

CREATE OR REPLACE FUNCTION app.channel_calendar(target_listing uuid)
RETURNS TABLE(nights date[], sellable boolean[], prices_cents integer[])
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH place AS MATERIALIZED (
        SELECT l.id, l.nightly_price_cents,
            (now() AT TIME ZONE l.time_zone)::date AS tonight,
            app.listing_open_for_booking(l.id) AND NOT EXISTS (
                SELECT 1 FROM app.listing_pms_properties m
                JOIN app.host_pms_connections h ON h.host_id = m.host_id AND h.provider = m.provider
                WHERE m.listing_id = l.id
            ) AS is_open
        FROM app.listings l
        WHERE l.id = target_listing
    ),
    taken AS MATERIALIZED (
        SELECT b.starts_on, b.ends_on
        FROM app.bookings b, place
        WHERE b.listing_id = place.id
          AND b.ends_on > place.tonight
          AND b.starts_on < place.tonight + 365
          AND (
              b.status IN ('requested', 'pending', 'confirmed')
              OR EXISTS (
                  SELECT 1 FROM app.booking_cancellations x
                  WHERE x.booking_id = b.id AND x.cancelled_by = 'host'
              )
          )
        UNION
        SELECT c.starts_on, c.ends_on
        FROM app.listing_calendar_blocks c, place
        WHERE c.listing_id = place.id
          AND c.ends_on > place.tonight
          AND c.starts_on < place.tonight + 365
    ),
    calendar AS (
        SELECT place.tonight + step AS night,
            coalesce(r.price_cents, place.nightly_price_cents) AS price_cents,
            place.is_open AND NOT EXISTS (
                SELECT 1 FROM taken t
                WHERE t.starts_on <= place.tonight + step AND t.ends_on > place.tonight + step
            ) AS is_free
        FROM place
        CROSS JOIN generate_series(0, 364) AS step
        LEFT JOIN app.listing_night_rates r
            ON r.listing_id = place.id AND r.night = place.tonight + step
    )
    SELECT array_agg(c.night ORDER BY c.night),
        array_agg(c.is_free AND c.price_cents IS NOT NULL ORDER BY c.night),
        array_agg(c.price_cents ORDER BY c.night)
    FROM calendar c
$$;

CREATE OR REPLACE FUNCTION app.purge_archived_listings(grace_days integer, batch_size integer)
RETURNS integer
LANGUAGE plpgsql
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

CREATE OR REPLACE FUNCTION app.expired_booking_requests(batch_size integer)
RETURNS TABLE(booking_id uuid, guest_id uuid)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, b.guest_id
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.status = 'requested'
      AND now() >= least(
          b.created_at + interval '12 hours',
          greatest(
              (b.starts_on + l.check_in_time) AT TIME ZONE l.time_zone,
              b.created_at + interval '1 hour'
          )
      )
    ORDER BY b.created_at
    LIMIT least(greatest(batch_size, 1), 500)
$$;

CREATE OR REPLACE FUNCTION app.stay_journey(after_booking_id uuid, batch_size integer)
RETURNS TABLE(booking_id uuid, listing_title text, status text, payment_status text, guest_id uuid, host_id uuid, guest_name text, starts_on date, ends_on date, check_in_time text, check_out_time text, time_zone text, completed_at timestamp with time zone, checked_in_at timestamp with time zone, checked_out_at timestamp with time zone, has_arrival_guide boolean, guest_reviewed boolean, host_reviewed boolean, guest_review_published boolean, host_review_published boolean, sent_notifications text[], posted_events text[], cancelled_by text, cancellation_refund_cents integer, report_status text, report_refund_cents integer)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id, l.title, b.status, coalesce(p.status, ''), b.guest_id, l.host_id,
           coalesce(n.display_name, ''), b.starts_on, b.ends_on,
           to_char(l.check_in_time, 'HH24:MI'), to_char(l.check_out_time, 'HH24:MI'), l.time_zone,
           b.completed_at, s.checked_in_at, s.checked_out_at,
           EXISTS (SELECT 1 FROM app.listing_arrival_guides a WHERE a.listing_id = l.id),
           r.id IS NOT NULL, g.id IS NOT NULL,
           r.published_at IS NOT NULL, g.published_at IS NOT NULL,
           ARRAY(SELECT x.kind || ':' || x.account_id::text FROM app.notifications x WHERE x.booking_id = b.id),
           ARRAY(SELECT m.event_kind FROM app.messages m WHERE m.booking_id = b.id AND m.event_kind IS NOT NULL),
           coalesce(c.cancelled_by, ''), coalesce(c.refund_cents, 0),
           coalesce(q.status, ''), coalesce(q.refund_cents, 0)
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.payments p ON p.booking_id = b.id
    LEFT JOIN app.account_names n ON n.account_id = b.guest_id
    LEFT JOIN app.booking_stays s ON s.booking_id = b.id
    LEFT JOIN app.listing_reviews r ON r.booking_id = b.id
    LEFT JOIN app.guest_reviews g ON g.booking_id = b.id
    LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id
    LEFT JOIN app.stay_reports q ON q.booking_id = b.id
    WHERE b.id > after_booking_id
      AND (
          (b.status = 'completed' AND b.completed_at > now() - interval '21 days')
          OR (b.status <> 'completed' AND b.ends_on >= current_date - 1)
      )
    ORDER BY b.id
    LIMIT least(greatest(batch_size, 1), 500)
$$;

CREATE OR REPLACE FUNCTION app.email_booking(target_booking uuid, recipient uuid)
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

CREATE OR REPLACE FUNCTION app.complete_finished_stays(batch_size integer)
RETURNS SETOF uuid
LANGUAGE sql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    WITH due AS (
        SELECT b.id,
               least(now(), (b.ends_on + l.check_out_time) AT TIME ZONE l.time_zone) AS finished_at
        FROM app.bookings b
        JOIN app.listings l ON l.id = b.listing_id
        WHERE b.status = 'confirmed'
          AND (
              (b.ends_on + l.check_out_time) AT TIME ZONE l.time_zone <= now()
              OR EXISTS (
                  SELECT 1 FROM app.booking_stays s
                  WHERE s.booking_id = b.id
                    AND s.checked_out_at IS NOT NULL
                    AND (s.checked_out_at AT TIME ZONE l.time_zone)::date >= b.ends_on
              )
          )
        ORDER BY b.ends_on, b.id
        LIMIT least(greatest(batch_size, 1), 500)
    )
    UPDATE app.bookings b
    SET status = 'completed', completed_at = due.finished_at
    FROM due
    WHERE b.id = due.id AND b.status = 'confirmed'
    RETURNING b.id
$$;

CREATE OR REPLACE FUNCTION app.account_deletion_blockers()
RETURNS TABLE(reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT NULL::text, NULL::uuid, NULL::text WHERE false
$$;

ALTER TABLE app.bookings NO FORCE ROW LEVEL SECURITY;
ALTER TABLE app.booking_cancellations NO FORCE ROW LEVEL SECURITY;
UPDATE app.bookings SET status = 'cancelled' WHERE status = 'awaiting_payment';
UPDATE app.booking_cancellations SET cancelled_by = 'team' WHERE cancelled_by = 'payment_failed';
ALTER TABLE app.bookings FORCE ROW LEVEL SECURITY;
ALTER TABLE app.booking_cancellations FORCE ROW LEVEL SECURITY;

DROP POLICY booking_cancellations_payment_failed ON app.booking_cancellations;
DROP POLICY bookings_payment_failed ON app.bookings;
DROP POLICY bookings_checkout_ended ON app.bookings;
DROP POLICY bookings_hold_placed ON app.bookings;
DROP POLICY listing_arrival_guides_select ON app.listing_arrival_guides;
CREATE POLICY listing_arrival_guides_select ON app.listing_arrival_guides
    FOR SELECT TO __APP_ROLE__
    USING (
        host_id = app.current_user_id()
        OR EXISTS (
            SELECT 1 FROM app.bookings b
            WHERE b.listing_id = listing_arrival_guides.listing_id
              AND b.guest_id = app.current_user_id()
              AND b.status = 'confirmed'
              AND current_date BETWEEN b.starts_on - 3 AND b.ends_on
        )
    );

DROP POLICY message_private_bodies_select ON app.message_private_bodies;
CREATE POLICY message_private_bodies_select ON app.message_private_bodies
    FOR SELECT TO __APP_ROLE__
    USING (EXISTS (
        SELECT 1 FROM app.bookings b
        JOIN app.listings l ON l.id = b.listing_id
        WHERE b.id = message_private_bodies.booking_id
          AND (
              l.host_id = app.current_user_id()
              OR (
                  b.guest_id = app.current_user_id()
                  AND b.status = 'confirmed'
                  AND current_date BETWEEN b.starts_on - 3 AND b.ends_on
              )
          )
    ));

DROP TABLE app.guest_payments;

DROP POLICY bookings_insert ON app.bookings;
CREATE POLICY bookings_insert ON app.bookings
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (
        guest_id = app.current_user_id()
        AND status = 'requested'
        AND completed_at IS NULL
        AND decided_at IS NULL
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.status = 'published' AND l.host_id <> app.current_user_id()
        )
    );

DROP POLICY bookings_select ON app.bookings;
CREATE POLICY bookings_select ON app.bookings
    FOR SELECT TO __APP_ROLE__
    USING (
        guest_id = app.current_user_id()
        OR EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_id AND l.host_id = app.current_user_id()
        )
    );

DROP POLICY bookings_cancel_by_team ON app.bookings;
CREATE POLICY bookings_cancel_by_team ON app.bookings
    FOR UPDATE TO __APP_ROLE__
    USING (
        app.is_admin()
        AND status IN ('requested', 'pending', 'confirmed')
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'team'
        )
    )
    WITH CHECK (
        app.is_admin()
        AND status = 'cancelled'
        AND EXISTS (
            SELECT 1 FROM app.booking_cancellations c
            WHERE c.booking_id = bookings.id AND c.cancelled_by = 'team'
        )
    );

ALTER TABLE app.booking_cancellations
    DROP CONSTRAINT booking_cancellations_cancelled_by_check,
    ADD CONSTRAINT booking_cancellations_cancelled_by_check
        CHECK (cancelled_by IN ('guest', 'host', 'expired', 'team'));

ALTER TABLE app.bookings
    DROP CONSTRAINT bookings_paid_needs_a_hold,
    DROP CONSTRAINT bookings_awaiting_payment_paid_only,
    DROP CONSTRAINT bookings_requested_at_paid_only;

ALTER TABLE app.bookings
    DROP CONSTRAINT bookings_no_overlap,
    DROP CONSTRAINT bookings_status_check,
    ADD CONSTRAINT bookings_status_check
        CHECK (status IN ('requested', 'declined', 'pending', 'confirmed', 'cancelled', 'completed')),
    ADD CONSTRAINT bookings_no_overlap EXCLUDE USING gist (
        listing_id WITH =,
        daterange(starts_on, ends_on, '[)') WITH &&
    ) WHERE (status IN ('requested', 'pending', 'confirmed'));

DROP TRIGGER bookings_one_trip_at_a_time ON app.bookings;
CREATE TRIGGER bookings_one_trip_at_a_time
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    WHEN (NEW.status IN ('requested', 'pending', 'confirmed'))
    EXECUTE FUNCTION app.refuse_overlapping_trip();

DROP TRIGGER bookings_keep_off_blocked_dates_insert ON app.bookings;
CREATE TRIGGER bookings_keep_off_blocked_dates_insert
    BEFORE INSERT ON app.bookings
    FOR EACH ROW
    WHEN (NEW.status IN ('requested', 'pending'))
    EXECUTE FUNCTION app.keep_bookings_off_blocked_dates();

ALTER TABLE app.bookings
    DROP COLUMN shown_to_host,
    DROP COLUMN requested_at,
    DROP COLUMN pays_here;
END
$undo$;
-- +goose StatementEnd
