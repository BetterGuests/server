-- +goose Up

CREATE POLICY host_pms_tokens_migrator_select ON app.host_pms_tokens
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);
CREATE POLICY host_pms_sign_ins_migrator_select ON app.host_pms_sign_ins
    FOR SELECT TO __MIGRATOR_ROLE__ USING (true);

-- +goose StatementBegin
CREATE FUNCTION app.listing_awaits_calendar(target uuid)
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

REVOKE ALL ON FUNCTION app.listing_awaits_calendar(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.listing_awaits_calendar(uuid) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.listing_awaits_calendar(uuid);
DROP POLICY host_pms_sign_ins_migrator_select ON app.host_pms_sign_ins;
DROP POLICY host_pms_tokens_migrator_select ON app.host_pms_tokens;
