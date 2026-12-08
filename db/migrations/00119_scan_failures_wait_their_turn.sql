-- +goose Up

CREATE TABLE app.property_proof_scan_failures (
    proof_id  uuid PRIMARY KEY REFERENCES app.property_proofs (id) ON DELETE CASCADE,
    failed_at timestamptz NOT NULL
);

ALTER TABLE app.property_proof_scan_failures ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.property_proof_scan_failures FORCE ROW LEVEL SECURITY;

CREATE POLICY property_proof_scan_failures_admin_select ON app.property_proof_scan_failures
    FOR SELECT TO __APP_ROLE__
    USING (app.is_admin());

CREATE POLICY property_proof_scan_failures_migrator ON app.property_proof_scan_failures
    FOR ALL TO __MIGRATOR_ROLE__
    USING (true)
    WITH CHECK (true);

GRANT SELECT ON app.property_proof_scan_failures TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.record_property_proof_scan_failure(target_id uuid)
RETURNS void
LANGUAGE sql
VOLATILE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    INSERT INTO app.property_proof_scan_failures (proof_id, failed_at)
    SELECT p.id, clock_timestamp() FROM app.property_proofs p WHERE p.id = target_id
    ON CONFLICT (proof_id) DO UPDATE SET failed_at = excluded.failed_at
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.record_property_proof_scan_failure(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.record_property_proof_scan_failure(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.property_proofs_due_for_scan(batch_size integer)
RETURNS TABLE (
    id uuid,
    object_key text,
    content_type text,
    owner_name text,
    id_name text,
    address_line1 text,
    city text,
    postal_code text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.id, p.object_key, coalesce(p.content_type, ''), coalesce(p.owner_name, ''),
        concat_ws(' ', nullif(n.first_name, ''), nullif(n.middle_name, ''), nullif(n.last_name, ''), nullif(n.suffix, '')),
        coalesce(l.address_line1, ''), coalesce(l.city, ''), coalesce(l.postal_code, '')
    FROM app.property_proofs p
    JOIN app.listings l ON l.id = p.listing_id
    LEFT JOIN LATERAL (
        SELECT first_name, middle_name, last_name, suffix
        FROM app.identity_names
        WHERE account_id = p.host_id
        ORDER BY verified_at DESC, verification_id
        LIMIT 1
    ) n ON true
    LEFT JOIN app.property_proof_scan_failures f ON f.proof_id = p.id
    WHERE p.status = 'submitted'
      AND p.object_key IS NOT NULL
      AND p.file_deleted_at IS NULL
      AND NOT EXISTS (SELECT 1 FROM app.property_proof_scans s WHERE s.proof_id = p.id)
    ORDER BY f.failed_at NULLS FIRST, p.created_at, p.id
    LIMIT least(greatest(batch_size, 1), 100)
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.property_proofs_due_for_scan(batch_size integer)
RETURNS TABLE (
    id uuid,
    object_key text,
    content_type text,
    owner_name text,
    id_name text,
    address_line1 text,
    city text,
    postal_code text
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT p.id, p.object_key, coalesce(p.content_type, ''), coalesce(p.owner_name, ''),
        concat_ws(' ', nullif(n.first_name, ''), nullif(n.middle_name, ''), nullif(n.last_name, ''), nullif(n.suffix, '')),
        coalesce(l.address_line1, ''), coalesce(l.city, ''), coalesce(l.postal_code, '')
    FROM app.property_proofs p
    JOIN app.listings l ON l.id = p.listing_id
    LEFT JOIN LATERAL (
        SELECT first_name, middle_name, last_name, suffix
        FROM app.identity_names
        WHERE account_id = p.host_id
        ORDER BY verified_at DESC, verification_id
        LIMIT 1
    ) n ON true
    WHERE p.status = 'submitted'
      AND p.object_key IS NOT NULL
      AND p.file_deleted_at IS NULL
      AND NOT EXISTS (SELECT 1 FROM app.property_proof_scans s WHERE s.proof_id = p.id)
    ORDER BY p.created_at, p.id
    LIMIT least(greatest(batch_size, 1), 100)
$$;
-- +goose StatementEnd

DROP FUNCTION app.record_property_proof_scan_failure(uuid);
DROP TABLE app.property_proof_scan_failures;
