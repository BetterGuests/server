-- +goose Up
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_review_reasons_check,
    ADD CONSTRAINT identity_sessions_review_reasons_check CHECK (review_reasons <@ ARRAY[
        'barcode_unreadable', 'mrz_unreadable', 'mrz_check_failed', 'document_expired',
        'fields_inconsistent', 'quality_low', 'processing_error', 'unsupported_document',
        'under_age']::text[]);

-- +goose Down
UPDATE app.identity_sessions SET review_reasons = array_remove(review_reasons, 'under_age')
    WHERE 'under_age' = ANY (review_reasons);
ALTER TABLE app.identity_sessions
    DROP CONSTRAINT identity_sessions_review_reasons_check,
    ADD CONSTRAINT identity_sessions_review_reasons_check CHECK (review_reasons <@ ARRAY[
        'barcode_unreadable', 'mrz_unreadable', 'mrz_check_failed', 'document_expired',
        'fields_inconsistent', 'quality_low', 'processing_error', 'unsupported_document']::text[]);
