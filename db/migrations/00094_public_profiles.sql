-- +goose Up

-- +goose StatementBegin
CREATE FUNCTION app.public_profile(target uuid)
RETURNS TABLE (display_name text, avatar_url text, member_since timestamptz)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT COALESCE(n.display_name, ''), COALESCE(n.avatar_url, ''), a.created_at
    FROM app.accounts a
    LEFT JOIN app.account_names n ON n.account_id = a.id
    WHERE a.id = target
      AND NOT app.is_banned(a.id)
      AND NOT EXISTS (SELECT 1 FROM app.account_deletions d WHERE d.account_id = a.id)
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.public_guest_reviews(target uuid, batch_size integer)
RETURNS TABLE (
    id uuid,
    author_name text,
    rating integer,
    comment text,
    created_at timestamptz,
    total integer,
    average double precision
)
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT g.id, COALESCE(g.author_name, ''), g.rating, g.comment, g.created_at,
           (count(*) OVER ())::integer, (round(avg(g.rating) OVER (), 2))::double precision
    FROM app.guest_reviews g
    WHERE g.guest_id = target AND g.published_at IS NOT NULL
      AND EXISTS (SELECT 1 FROM app.public_profile(target))
    ORDER BY g.created_at DESC, g.id
    LIMIT least(greatest(batch_size, 1), 100)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.public_profile(uuid) FROM PUBLIC;
REVOKE ALL ON FUNCTION app.public_guest_reviews(uuid, integer) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.public_profile(uuid) TO __APP_ROLE__;
GRANT EXECUTE ON FUNCTION app.public_guest_reviews(uuid, integer) TO __APP_ROLE__;

-- +goose Down

DROP FUNCTION app.public_guest_reviews(uuid, integer);
DROP FUNCTION app.public_profile(uuid);
