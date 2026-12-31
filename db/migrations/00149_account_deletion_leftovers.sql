-- +goose Up

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.delete_account_data(emails text[])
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
    INSERT INTO app.released_documents (id, host_id, object_key)
    SELECT gen_random_uuid(), l.host_id, regexp_replace(p.object_key, '\.sized\.jpg$', '.card.jpg')
    FROM app.listing_photos p
    JOIN app.listings l ON l.id = p.listing_id
    WHERE l.host_id = target AND length(p.object_key) <= 300 AND p.object_key ~ '\.sized\.jpg$';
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

CREATE POLICY host_pms_tokens_erasure_delete ON app.host_pms_tokens
    FOR DELETE TO __MIGRATOR_ROLE__ USING (app.account_is_deleted(host_id));

DELETE FROM app.host_pms_tokens t
WHERE EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id = t.host_id);

INSERT INTO app.released_documents (id, host_id, object_key)
SELECT gen_random_uuid(), r.host_id, regexp_replace(r.object_key, '\.sized\.jpg$', '.card.jpg')
FROM app.released_documents r
JOIN app.account_deletions d ON d.account_id = r.host_id
WHERE r.object_key ~ '\.sized\.jpg$'
  AND NOT EXISTS (
      SELECT 1 FROM app.released_documents c
      WHERE c.object_key = regexp_replace(r.object_key, '\.sized\.jpg$', '.card.jpg')
  );

-- +goose Down

DROP POLICY host_pms_tokens_erasure_delete ON app.host_pms_tokens;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.delete_account_data(emails text[])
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
