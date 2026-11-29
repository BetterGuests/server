-- +goose Up
-- Sessions stuck in processing (the service stopped between submit and
-- recording the result) go to manual review after 15 minutes instead of
-- waiting for the review limit.

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_close_stale_sessions(review_limit interval)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    expired integer;
    closed integer;
BEGIN
    UPDATE app.identity_sessions SET state = 'expired', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND expires_at <= now();
    GET DIAGNOSTICS expired = ROW_COUNT;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'review_window_closed', updated_at = now()
    WHERE state IN ('manual_review', 'processing') AND submitted_at <= now() - least(review_limit, interval '90 days');
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    -- A session left in processing (the service stopped mid-check) goes to a
    -- person after 15 minutes. Never to verified; fail closed.
    UPDATE app.identity_sessions
    SET state = 'manual_review',
        review_reasons = (SELECT array_agg(DISTINCT r) FROM unnest(review_reasons || ARRAY['processing_error']) r),
        updated_at = now()
    WHERE state = 'processing' AND submitted_at <= now() - interval '15 minutes'
      AND submitted_at > now() - least(review_limit, interval '90 days');
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions SET state = 'cancelled', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'account_deleted', updated_at = now()
    WHERE state IN ('processing', 'manual_review') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    RETURN expired + closed;
END;
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.identity_close_stale_sessions(review_limit interval)
RETURNS integer
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
DECLARE
    expired integer;
    closed integer;
BEGIN
    UPDATE app.identity_sessions SET state = 'expired', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND expires_at <= now();
    GET DIAGNOSTICS expired = ROW_COUNT;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'review_window_closed', updated_at = now()
    WHERE state IN ('manual_review', 'processing') AND submitted_at <= now() - least(review_limit, interval '90 days');
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions SET state = 'cancelled', updated_at = now()
    WHERE state IN ('awaiting_document', 'document_received') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    expired := expired + closed;
    UPDATE app.identity_sessions
    SET state = 'rejected', decision_reason = 'account_deleted', updated_at = now()
    WHERE state IN ('processing', 'manual_review') AND app.account_is_deleted(account_id);
    GET DIAGNOSTICS closed = ROW_COUNT;
    RETURN expired + closed;
END;
$$;
-- +goose StatementEnd
