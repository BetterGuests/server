-- +goose Up

CREATE TABLE app.account_deletions (
    account_id        uuid PRIMARY KEY REFERENCES app.accounts(id),
    deleted_at        timestamptz NOT NULL DEFAULT now(),
    signin_removed_at timestamptz
);

CREATE INDEX account_deletions_signin_pending_idx ON app.account_deletions (deleted_at)
    WHERE signin_removed_at IS NULL;

ALTER TABLE app.account_deletions ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.account_deletions FORCE ROW LEVEL SECURITY;

CREATE POLICY account_deletions_select ON app.account_deletions
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id() OR app.is_admin());

GRANT SELECT ON app.account_deletions TO __APP_ROLE__;

CREATE POLICY account_deletions_erasure_select ON app.account_deletions
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY account_deletions_erasure_insert ON app.account_deletions
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (true);

CREATE POLICY account_deletions_erasure_update ON app.account_deletions
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY accounts_erasure_select ON app.accounts
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY accounts_erasure_update ON app.accounts
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY account_names_erasure_select ON app.account_names
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY account_names_erasure_insert ON app.account_names
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (true);

CREATE POLICY account_names_erasure_update ON app.account_names
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY bookings_erasure_select ON app.bookings
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY payments_erasure_select ON app.payments
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY booking_cancellations_erasure_select ON app.booking_cancellations
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY booking_settlements_erasure_select ON app.booking_settlements
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY failed_refunds_erasure_select ON app.failed_refunds
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listings_erasure_select ON app.listings
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listings_erasure_update ON app.listings
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY listing_suspensions_erasure_select ON app.listing_suspensions
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_suspensions_erasure_insert ON app.listing_suspensions
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (true);

CREATE POLICY listing_suspensions_erasure_update ON app.listing_suspensions
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY listing_reviews_erasure_select ON app.listing_reviews
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_reviews_erasure_update ON app.listing_reviews
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY guest_reviews_erasure_select ON app.guest_reviews
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY guest_reviews_erasure_update ON app.guest_reviews
    FOR UPDATE TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

CREATE POLICY review_summaries_erasure_select ON app.review_summaries
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY review_summaries_erasure_delete ON app.review_summaries
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_photos_erasure_select ON app.listing_photos
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_photos_erasure_delete ON app.listing_photos
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_arrival_guides_erasure_select ON app.listing_arrival_guides
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_arrival_guides_erasure_delete ON app.listing_arrival_guides
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_auto_messages_erasure_select ON app.listing_auto_messages
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_auto_messages_erasure_delete ON app.listing_auto_messages
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_links_erasure_select ON app.listing_calendar_links
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_links_erasure_delete ON app.listing_calendar_links
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_feeds_erasure_select ON app.listing_calendar_feeds
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_feeds_erasure_delete ON app.listing_calendar_feeds
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_blocks_erasure_select ON app.listing_calendar_blocks
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY listing_calendar_blocks_erasure_delete ON app.listing_calendar_blocks
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY booking_task_submissions_erasure_select ON app.booking_task_submissions
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY property_proofs_erasure_select ON app.property_proofs
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY property_proofs_erasure_delete ON app.property_proofs
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY property_proof_attachments_erasure_select ON app.property_proof_attachments
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY property_proof_inquiries_erasure_select ON app.property_proof_inquiries
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY released_documents_erasure_select ON app.released_documents
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY released_documents_erasure_insert ON app.released_documents
    FOR INSERT TO __MIGRATOR_ROLE__
    WITH CHECK (true);

CREATE POLICY age_confirmations_erasure_select ON app.age_confirmations
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY age_confirmations_erasure_delete ON app.age_confirmations
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY email_preferences_erasure_select ON app.email_preferences
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY email_preferences_erasure_delete ON app.email_preferences
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY notifications_erasure_select ON app.notifications
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY notifications_erasure_delete ON app.notifications
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY message_emails_erasure_select ON app.message_emails
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY message_emails_erasure_delete ON app.message_emails
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY message_reactions_erasure_select ON app.message_reactions
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY message_reactions_erasure_delete ON app.message_reactions
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY feedback_erasure_select ON app.feedback
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY feedback_erasure_delete ON app.feedback
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY waitlist_signups_erasure_select ON app.waitlist_signups
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY waitlist_signups_erasure_delete ON app.waitlist_signups
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

-- +goose StatementBegin
CREATE FUNCTION app.account_is_deleted(target_account uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id = target_account)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.account_is_deleted(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.account_is_deleted(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.account_deletion_blockers()
RETURNS TABLE (reason text, booking_id uuid, listing_title text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT 'payment_open', b.id, l.title
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE (b.guest_id = app.current_user_id() AND b.status IN ('requested', 'pending'))
       OR (l.host_id = app.current_user_id() AND b.status = 'pending')
    UNION ALL
    SELECT 'refund_failed', b.id, l.title
    FROM app.failed_refunds f
    JOIN app.bookings b ON b.id = f.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    WHERE b.guest_id = app.current_user_id() AND f.resolved_at IS NULL
    UNION ALL
    SELECT 'payout_owed', b.id, l.title
    FROM app.payments p
    JOIN app.bookings b ON b.id = p.booking_id
    JOIN app.listings l ON l.id = b.listing_id
    LEFT JOIN app.booking_settlements s ON s.booking_id = b.id
    LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id
    WHERE p.host_id = app.current_user_id()
      AND p.status = 'succeeded'
      AND s.status IS DISTINCT FROM 'settled'
      AND (
        b.status IN ('confirmed', 'completed')
        OR (b.status = 'cancelled' AND c.refund_cents < c.amount_cents)
      )
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.account_deletion_blockers() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.account_deletion_blockers() TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.account_hosted_stays_ahead()
RETURNS TABLE (booking_id uuid)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT b.id
    FROM app.bookings b
    JOIN app.listings l ON l.id = b.listing_id
    WHERE l.host_id = app.current_user_id() AND b.status = 'confirmed' AND b.ends_on >= current_date
    ORDER BY b.starts_on, b.id
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.account_hosted_stays_ahead() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.account_hosted_stays_ahead() TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.account_trips_ahead()
RETURNS integer
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT count(*)::integer
    FROM app.bookings b
    WHERE b.guest_id = app.current_user_id() AND b.status = 'confirmed' AND b.ends_on >= current_date
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.account_trips_ahead() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.account_trips_ahead() TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.remove_finished_stay_data()
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    DELETE FROM app.listing_arrival_guides g
    USING app.account_deletions d
    WHERE g.host_id = d.account_id
      AND NOT EXISTS (
        SELECT 1 FROM app.bookings b
        WHERE b.listing_id = g.listing_id AND b.status = 'confirmed' AND b.ends_on >= current_date - 1
      );

    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT t.id, t.guest_id, t.photo_url
    FROM app.booking_task_submissions t
    JOIN app.account_deletions d ON d.account_id = t.guest_id
    JOIN app.bookings b ON b.id = t.booking_id
    LEFT JOIN app.booking_settlements s ON s.booking_id = b.id
    WHERE length(t.photo_url) <= 300
      AND t.photo_url !~ '^(/|https?:)'
      AND (b.status = 'cancelled' OR s.status = 'settled')
    ON CONFLICT (id) DO NOTHING
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.remove_finished_stay_data() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.remove_finished_stay_data() TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.delete_account_data(emails text[])
RETURNS void
LANGUAGE plpgsql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    target uuid := app.current_user_id();
BEGIN
    PERFORM 1 FROM app.accounts a WHERE a.id = target FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'no account to delete' USING ERRCODE = 'no_data_found';
    END IF;
    IF EXISTS (
        SELECT 1 FROM app.account_deletion_blockers() x WHERE x.reason IN ('payment_open', 'refund_failed')
    ) THEN
        RAISE EXCEPTION 'a payment is still open' USING ERRCODE = 'restrict_violation';
    END IF;

    INSERT INTO app.account_deletions (account_id) VALUES (target) ON CONFLICT (account_id) DO NOTHING;

    INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
    SELECT l.id, l.host_id, 'The host deleted their account', 'account_deleted'
    FROM app.listings l WHERE l.host_id = target
    ON CONFLICT (listing_id) DO UPDATE
    SET reason = EXCLUDED.reason, paused_by = 'account_deleted', created_at = now(), lifted_at = NULL, lifted_by = NULL;

    INSERT INTO app.account_names (account_id, display_name, avatar_url) VALUES (target, 'Deleted user', NULL)
    ON CONFLICT (account_id) DO UPDATE SET display_name = 'Deleted user', avatar_url = NULL, updated_at = now();

    UPDATE app.listings SET host_name = 'Deleted user', host_avatar_url = NULL, updated_at = now()
    WHERE host_id = target;

    UPDATE app.listings l SET status = 'draft', address_line1 = '', address_line2 = NULL, postal_code = NULL, place_id = NULL,
        latitude = round(l.latitude::numeric, 1), longitude = round(l.longitude::numeric, 1)
    WHERE l.host_id = target AND NOT EXISTS (SELECT 1 FROM app.bookings b WHERE b.listing_id = l.id);

    UPDATE app.listing_reviews SET author_name = 'Deleted user' WHERE guest_id = target;
    UPDATE app.guest_reviews SET author_name = 'Deleted user' WHERE host_id = target;
    DELETE FROM app.review_summaries WHERE guest_id = target;

    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT p.id, l.host_id, p.object_key
    FROM app.listing_photos p
    JOIN app.listings l ON l.id = p.listing_id
    WHERE l.host_id = target AND length(p.object_key) <= 300 AND p.object_key !~ '^(/|https?:)'
    ON CONFLICT (id) DO NOTHING;
    DELETE FROM app.listing_photos p USING app.listings l WHERE l.id = p.listing_id AND l.host_id = target;

    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT gen_random_uuid(), a.id, a.banner_key FROM app.accounts a
    WHERE a.id = target AND a.banner_key IS NOT NULL;
    UPDATE app.accounts SET banner_key = NULL WHERE id = target;

    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT a.id, a.host_id, a.object_key
    FROM app.property_proof_attachments a
    JOIN app.property_proofs p ON p.id = a.proof_id
    WHERE p.host_id = target AND a.file_deleted_at IS NULL
      AND (p.revoked_at IS NULL OR p.revoked_at < now() - make_interval(days => 90))
    ON CONFLICT (id) DO NOTHING;
    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT p.id, p.host_id, p.object_key
    FROM app.property_proofs p
    WHERE p.host_id = target AND p.object_key IS NOT NULL AND p.file_deleted_at IS NULL
      AND (p.revoked_at IS NULL OR p.revoked_at < now() - make_interval(days => 90))
    ON CONFLICT (id) DO NOTHING;
    INSERT INTO app.released_documents (id, host_id, persona_inquiry_id)
    SELECT i.id, i.host_id, i.persona_inquiry_id
    FROM app.property_proof_inquiries i
    WHERE i.host_id = target AND i.redacted_at IS NULL
      AND NOT EXISTS (
        SELECT 1 FROM app.property_proofs p
        WHERE p.persona_inquiry_id = i.persona_inquiry_id AND p.revoked_at >= now() - make_interval(days => 90)
      )
    ON CONFLICT (id) DO NOTHING;
    DELETE FROM app.property_proofs p
    WHERE p.host_id = target AND (p.revoked_at IS NULL OR p.revoked_at < now() - make_interval(days => 90));

    DELETE FROM app.listing_auto_messages WHERE host_id = target;
    DELETE FROM app.listing_calendar_blocks WHERE host_id = target;
    DELETE FROM app.listing_calendar_feeds WHERE host_id = target;
    DELETE FROM app.listing_calendar_links WHERE host_id = target;

    DELETE FROM app.age_confirmations WHERE account_id = target;
    DELETE FROM app.email_preferences WHERE account_id = target;
    DELETE FROM app.notifications WHERE account_id = target;
    DELETE FROM app.message_emails WHERE recipient_id = target;
    DELETE FROM app.message_reactions WHERE account_id = target;
    DELETE FROM app.feedback WHERE account_id = target;
    DELETE FROM app.waitlist_signups w
    WHERE lower(w.email::text) IN (SELECT lower(e) FROM unnest(emails) AS e);

    PERFORM app.remove_finished_stay_data();
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.delete_account_data(text[]) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.delete_account_data(text[]) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.account_signins_to_remove(batch_size integer)
RETURNS TABLE (account_id uuid, clerk_user_id text)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT d.account_id, a.clerk_user_id
    FROM app.account_deletions d
    JOIN app.accounts a ON a.id = d.account_id
    WHERE d.signin_removed_at IS NULL AND a.clerk_user_id IS NOT NULL
    ORDER BY d.deleted_at, d.account_id
    LIMIT least(greatest(batch_size, 1), 500)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.account_signins_to_remove(integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.account_signins_to_remove(integer) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.mark_account_signin_removed(target_account uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    UPDATE app.account_deletions SET signin_removed_at = now()
    WHERE account_id = target_account AND signin_removed_at IS NULL
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.mark_account_signin_removed(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.mark_account_signin_removed(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.refuse_deleted_account_booking()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF NOT (OLD.status = 'requested' AND NEW.status = 'pending') THEN
            RETURN NEW;
        END IF;
    END IF;
    IF app.account_is_deleted(NEW.guest_id)
       OR EXISTS (SELECT 1 FROM app.listings l WHERE l.id = NEW.listing_id AND app.account_is_deleted(l.host_id)) THEN
        RAISE EXCEPTION 'account is deleted' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.refuse_deleted_account_booking() FROM PUBLIC;

CREATE TRIGGER bookings_refuse_deleted_account
    BEFORE INSERT OR UPDATE OF status ON app.bookings
    FOR EACH ROW
    EXECUTE FUNCTION app.refuse_deleted_account_booking();

-- +goose StatementBegin
CREATE FUNCTION app.skip_notice_to_deleted_account()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF app.account_is_deleted(NEW.account_id) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.skip_notice_to_deleted_account() FROM PUBLIC;

CREATE TRIGGER notifications_skip_deleted_account
    BEFORE INSERT ON app.notifications
    FOR EACH ROW
    EXECUTE FUNCTION app.skip_notice_to_deleted_account();

-- +goose StatementBegin
CREATE FUNCTION app.skip_email_to_deleted_account()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF app.account_is_deleted(NEW.recipient_id) THEN
        RETURN NULL;
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.skip_email_to_deleted_account() FROM PUBLIC;

CREATE TRIGGER message_emails_skip_deleted_account
    BEFORE INSERT ON app.message_emails
    FOR EACH ROW
    EXECUTE FUNCTION app.skip_email_to_deleted_account();

-- +goose StatementBegin
CREATE FUNCTION app.keep_deleted_account_listings_paused()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    IF OLD.paused_by = 'account_deleted' AND OLD.lifted_at IS NULL AND NEW.lifted_at IS NOT NULL THEN
        RAISE EXCEPTION 'the host deleted their account' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NEW;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.keep_deleted_account_listings_paused() FROM PUBLIC;

CREATE TRIGGER listing_suspensions_keep_deleted_paused
    BEFORE UPDATE ON app.listing_suspensions
    FOR EACH ROW
    EXECUTE FUNCTION app.keep_deleted_account_listings_paused();

ALTER TABLE app.listing_suspensions
    DROP CONSTRAINT listing_suspensions_paused_by_check,
    ADD CONSTRAINT listing_suspensions_paused_by_check
        CHECK (paused_by IN ('host_cancellations', 'team', 'verification', 'ban', 'account_deleted'));

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.listing_taken_down(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.listing_suspensions s
        WHERE s.listing_id = target AND s.paused_by IN ('team', 'account_deleted') AND s.lifted_at IS NULL
    )
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.listing_taken_down(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.listing_suspensions s
        WHERE s.listing_id = target AND s.paused_by = 'team' AND s.lifted_at IS NULL
    )
$$;
-- +goose StatementEnd

DELETE FROM app.listing_suspensions WHERE paused_by = 'account_deleted';

ALTER TABLE app.listing_suspensions
    DROP CONSTRAINT listing_suspensions_paused_by_check,
    ADD CONSTRAINT listing_suspensions_paused_by_check
        CHECK (paused_by IN ('host_cancellations', 'team', 'verification', 'ban')) NOT VALID;

DROP TRIGGER listing_suspensions_keep_deleted_paused ON app.listing_suspensions;
DROP TRIGGER message_emails_skip_deleted_account ON app.message_emails;
DROP TRIGGER notifications_skip_deleted_account ON app.notifications;
DROP TRIGGER bookings_refuse_deleted_account ON app.bookings;
DROP FUNCTION app.keep_deleted_account_listings_paused();
DROP FUNCTION app.skip_email_to_deleted_account();
DROP FUNCTION app.skip_notice_to_deleted_account();
DROP FUNCTION app.refuse_deleted_account_booking();
DROP FUNCTION app.mark_account_signin_removed(uuid);
DROP FUNCTION app.account_signins_to_remove(integer);
DROP FUNCTION app.delete_account_data(text[]);
DROP FUNCTION app.remove_finished_stay_data();
DROP FUNCTION app.account_trips_ahead();
DROP FUNCTION app.account_hosted_stays_ahead();
DROP FUNCTION app.account_deletion_blockers();
DROP FUNCTION app.account_is_deleted(uuid);

DROP POLICY account_deletions_erasure_select ON app.account_deletions;
DROP POLICY account_deletions_erasure_insert ON app.account_deletions;
DROP POLICY account_deletions_erasure_update ON app.account_deletions;
DROP POLICY accounts_erasure_select ON app.accounts;
DROP POLICY accounts_erasure_update ON app.accounts;
DROP POLICY account_names_erasure_select ON app.account_names;
DROP POLICY account_names_erasure_insert ON app.account_names;
DROP POLICY account_names_erasure_update ON app.account_names;
DROP POLICY bookings_erasure_select ON app.bookings;
DROP POLICY payments_erasure_select ON app.payments;
DROP POLICY booking_cancellations_erasure_select ON app.booking_cancellations;
DROP POLICY booking_settlements_erasure_select ON app.booking_settlements;
DROP POLICY failed_refunds_erasure_select ON app.failed_refunds;
DROP POLICY listings_erasure_select ON app.listings;
DROP POLICY listings_erasure_update ON app.listings;
DROP POLICY listing_suspensions_erasure_select ON app.listing_suspensions;
DROP POLICY listing_suspensions_erasure_insert ON app.listing_suspensions;
DROP POLICY listing_suspensions_erasure_update ON app.listing_suspensions;
DROP POLICY listing_reviews_erasure_select ON app.listing_reviews;
DROP POLICY listing_reviews_erasure_update ON app.listing_reviews;
DROP POLICY guest_reviews_erasure_select ON app.guest_reviews;
DROP POLICY guest_reviews_erasure_update ON app.guest_reviews;
DROP POLICY review_summaries_erasure_select ON app.review_summaries;
DROP POLICY review_summaries_erasure_delete ON app.review_summaries;
DROP POLICY listing_photos_erasure_select ON app.listing_photos;
DROP POLICY listing_photos_erasure_delete ON app.listing_photos;
DROP POLICY listing_arrival_guides_erasure_select ON app.listing_arrival_guides;
DROP POLICY listing_arrival_guides_erasure_delete ON app.listing_arrival_guides;
DROP POLICY listing_auto_messages_erasure_select ON app.listing_auto_messages;
DROP POLICY listing_auto_messages_erasure_delete ON app.listing_auto_messages;
DROP POLICY listing_calendar_links_erasure_select ON app.listing_calendar_links;
DROP POLICY listing_calendar_links_erasure_delete ON app.listing_calendar_links;
DROP POLICY listing_calendar_feeds_erasure_select ON app.listing_calendar_feeds;
DROP POLICY listing_calendar_feeds_erasure_delete ON app.listing_calendar_feeds;
DROP POLICY listing_calendar_blocks_erasure_select ON app.listing_calendar_blocks;
DROP POLICY listing_calendar_blocks_erasure_delete ON app.listing_calendar_blocks;
DROP POLICY booking_task_submissions_erasure_select ON app.booking_task_submissions;
DROP POLICY property_proofs_erasure_select ON app.property_proofs;
DROP POLICY property_proofs_erasure_delete ON app.property_proofs;
DROP POLICY property_proof_attachments_erasure_select ON app.property_proof_attachments;
DROP POLICY property_proof_inquiries_erasure_select ON app.property_proof_inquiries;
DROP POLICY released_documents_erasure_select ON app.released_documents;
DROP POLICY released_documents_erasure_insert ON app.released_documents;
DROP POLICY age_confirmations_erasure_select ON app.age_confirmations;
DROP POLICY age_confirmations_erasure_delete ON app.age_confirmations;
DROP POLICY email_preferences_erasure_select ON app.email_preferences;
DROP POLICY email_preferences_erasure_delete ON app.email_preferences;
DROP POLICY notifications_erasure_select ON app.notifications;
DROP POLICY notifications_erasure_delete ON app.notifications;
DROP POLICY message_emails_erasure_select ON app.message_emails;
DROP POLICY message_emails_erasure_delete ON app.message_emails;
DROP POLICY message_reactions_erasure_select ON app.message_reactions;
DROP POLICY message_reactions_erasure_delete ON app.message_reactions;
DROP POLICY feedback_erasure_select ON app.feedback;
DROP POLICY feedback_erasure_delete ON app.feedback;
DROP POLICY waitlist_signups_erasure_select ON app.waitlist_signups;
DROP POLICY waitlist_signups_erasure_delete ON app.waitlist_signups;


DROP TABLE app.account_deletions;
