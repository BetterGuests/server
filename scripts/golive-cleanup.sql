\set ON_ERROR_STOP on
\pset footer off

\if :{?live_since}
\else
    \echo 'Pass -v live_since=<time you switched to live Stripe keys>, for example -v live_since=2026-12-01T00:00:00Z'
    DO $$ BEGIN RAISE EXCEPTION 'live_since is required'; END $$;
\endif

\if :{?apply}
\else
    \set apply no
\endif

BEGIN;
SET LOCAL lock_timeout = '10s';
SELECT set_config('golive.live_since', :'live_since', true) AS live_since;

DO $$
DECLARE
    cutoff timestamptz := current_setting('golive.live_since')::timestamptz;
BEGIN
    IF NOT (SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user) THEN
        RAISE EXCEPTION 'Connect as the database admin. Row security would hide rows from %', current_user;
    END IF;
    IF cutoff > now() THEN
        RAISE EXCEPTION 'live_since % is in the future', cutoff;
    END IF;
    IF EXISTS (SELECT 1 FROM app.bookings WHERE created_at >= cutoff)
        OR EXISTS (SELECT 1 FROM app.payments WHERE created_at >= cutoff)
        OR EXISTS (SELECT 1 FROM app.host_payout_accounts WHERE created_at >= cutoff)
        OR EXISTS (SELECT 1 FROM app.stripe_customers WHERE created_at >= cutoff)
    THEN
        RAISE EXCEPTION 'Records exist from % or later. They may be live, so nothing was changed', cutoff;
    END IF;
END $$;

CREATE TEMPORARY VIEW golive_counts AS
SELECT 'bookings' AS item, count(*) AS total FROM app.bookings
UNION ALL SELECT 'payments', count(*) FROM app.payments
UNION ALL SELECT 'settlements', count(*) FROM app.booking_settlements
UNION ALL SELECT 'cancellations', count(*) FROM app.booking_cancellations
UNION ALL SELECT 'stay reports', count(*) FROM app.stay_reports
UNION ALL SELECT 'payment disputes', count(*) FROM app.payment_disputes
UNION ALL SELECT 'failed refunds', count(*) FROM app.failed_refunds
UNION ALL SELECT 'listing reviews', count(*) FROM app.listing_reviews
UNION ALL SELECT 'guest reviews', count(*) FROM app.guest_reviews
UNION ALL SELECT 'review summaries', count(*) FROM app.review_summaries
UNION ALL SELECT 'booking notifications', count(*) FROM app.notifications WHERE booking_id IS NOT NULL
UNION ALL SELECT 'booking messages', count(*) FROM app.messages m
    WHERE m.booking_id IS NOT NULL
        OR m.id IN (SELECT message_id FROM app.booking_auto_messages)
        OR m.id IN (SELECT message_id FROM app.message_private_bodies)
UNION ALL SELECT 'host payout accounts', count(*) FROM app.host_payout_accounts
UNION ALL SELECT 'saved Stripe customers', count(*) FROM app.stripe_customers
UNION ALL SELECT 'active test ID passes', count(*) FROM app.identity_verifications
    WHERE starts_with(persona_inquiry_id, 'test_skip_') AND revoked_at IS NULL
UNION ALL SELECT 'kept: accounts', count(*) FROM app.accounts
UNION ALL SELECT 'kept: listings', count(*) FROM app.listings
UNION ALL SELECT 'kept: conversations', count(*) FROM app.conversations
UNION ALL SELECT 'kept: messages', count(*) FROM app.messages
UNION ALL SELECT 'kept: other ID checks passed', count(*) FROM app.identity_verifications
    WHERE NOT starts_with(persona_inquiry_id, 'test_skip_') AND status = 'completed' AND revoked_at IS NULL
UNION ALL SELECT 'kept: listing pauses still active', count(*) FROM app.listing_suspensions WHERE lifted_at IS NULL;

\echo
\echo 'Before'
SELECT * FROM golive_counts;

CREATE TEMPORARY TABLE golive_messages ON COMMIT DROP AS
SELECT m.id, m.conversation_id FROM app.messages m
WHERE m.booking_id IS NOT NULL
    OR m.id IN (SELECT message_id FROM app.booking_auto_messages)
    OR m.id IN (SELECT message_id FROM app.message_private_bodies);

DELETE FROM app.message_private_bodies;
DELETE FROM app.booking_auto_messages;
DELETE FROM app.messages WHERE id IN (SELECT id FROM golive_messages);
DELETE FROM app.notifications WHERE booking_id IS NOT NULL;

DELETE FROM app.review_summaries;
DELETE FROM app.listing_reviews;
DELETE FROM app.guest_reviews;
UPDATE app.listings SET rating_avg = NULL, rating_count = 0
WHERE rating_avg IS NOT NULL OR rating_count <> 0;

DELETE FROM app.booking_task_submissions;
DELETE FROM app.booking_bundle_refunds;
DELETE FROM app.booking_stays;
DELETE FROM app.booking_cancellations;
DELETE FROM app.stay_reports;
DELETE FROM app.booking_settlements;
DELETE FROM app.payment_disputes;
DELETE FROM app.failed_refunds;
DELETE FROM app.payments;
DELETE FROM app.bookings;

DELETE FROM app.host_payout_accounts;
DELETE FROM app.stripe_customers;

UPDATE app.identity_verifications SET revoked_at = now(), updated_at = now()
WHERE starts_with(persona_inquiry_id, 'test_skip_') AND revoked_at IS NULL;

DELETE FROM app.conversations c
WHERE c.id IN (SELECT conversation_id FROM golive_messages)
    AND NOT EXISTS (SELECT 1 FROM app.messages m WHERE m.conversation_id = c.id);

UPDATE app.conversations c
SET last_message_at = latest.created_at, last_message_preview = left(latest.body, 200)
FROM (
    SELECT DISTINCT ON (conversation_id) conversation_id, created_at, body
    FROM app.messages
    ORDER BY conversation_id, created_at DESC, id DESC
) latest
WHERE latest.conversation_id = c.id
    AND c.id IN (SELECT conversation_id FROM golive_messages);

\echo
\echo 'After'
SELECT * FROM golive_counts;
DROP VIEW golive_counts;

SELECT :'apply' = 'yes' AS should_apply \gset
\if :should_apply
    COMMIT;
    \echo 'Applied. The changes are saved.'
\else
    ROLLBACK;
    \echo 'Preview only. Nothing was changed. Add -v apply=yes to save the changes.'
\endif
