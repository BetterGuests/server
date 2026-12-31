-- +goose Up

ALTER TABLE app.listings ADD COLUMN left_unlinked_at timestamptz;

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.listing_awaits_calendar(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = target
          AND NOT EXISTS (
              SELECT 1 FROM app.listing_pms_properties p WHERE p.listing_id = l.id
          )
          AND (
              EXISTS (
                  SELECT 1 FROM app.host_pms_connections c
                  WHERE c.host_id = l.host_id AND c.provider = 'hospitable'
              )
              OR EXISTS (
                  SELECT 1 FROM app.host_pms_tokens t
                  WHERE t.host_id = l.host_id AND t.provider = 'hospitable'
              )
              OR EXISTS (
                  SELECT 1 FROM app.host_pms_sign_ins s
                  WHERE s.host_id = l.host_id AND s.provider = 'hospitable'
              )
              OR (
                  l.left_unlinked_at IS NOT NULL
                  AND NOT EXISTS (SELECT 1 FROM app.host_pms_connections c WHERE c.host_id = l.host_id)
              )
          )
    )
$$;
-- +goose StatementEnd

-- +goose Down

-- +goose StatementBegin
CREATE OR REPLACE FUNCTION app.listing_awaits_calendar(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (
        SELECT 1 FROM app.listings l
        WHERE l.id = target
          AND NOT EXISTS (
              SELECT 1 FROM app.listing_pms_properties p WHERE p.listing_id = l.id
          )
          AND (
              EXISTS (
                  SELECT 1 FROM app.host_pms_connections c
                  WHERE c.host_id = l.host_id AND c.provider = 'hospitable'
              )
              OR EXISTS (
                  SELECT 1 FROM app.host_pms_tokens t
                  WHERE t.host_id = l.host_id AND t.provider = 'hospitable'
              )
              OR EXISTS (
                  SELECT 1 FROM app.host_pms_sign_ins s
                  WHERE s.host_id = l.host_id AND s.provider = 'hospitable'
              )
          )
    )
$$;
-- +goose StatementEnd

ALTER TABLE app.listings DROP COLUMN left_unlinked_at;
