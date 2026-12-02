-- +goose Up

CREATE TABLE app.wishlists (
    account_id uuid        NOT NULL REFERENCES app.accounts (id),
    id         uuid        NOT NULL,
    name       text        NOT NULL CHECK (length(name) BETWEEN 1 AND 50),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (account_id, id)
);

CREATE TABLE app.wishlist_stays (
    account_id  uuid        NOT NULL,
    wishlist_id uuid        NOT NULL,
    listing_id  uuid        NOT NULL REFERENCES app.listings (id) ON DELETE CASCADE,
    saved_at    timestamptz NOT NULL,
    PRIMARY KEY (account_id, wishlist_id, listing_id),
    FOREIGN KEY (account_id, wishlist_id) REFERENCES app.wishlists (account_id, id) ON DELETE CASCADE
);

CREATE INDEX wishlist_stays_listing_id_idx ON app.wishlist_stays (listing_id);

CREATE TABLE app.wishlist_imports (
    account_id  uuid        NOT NULL REFERENCES app.accounts (id),
    wishlist_id uuid        NOT NULL,
    imported_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, wishlist_id)
);

ALTER TABLE app.wishlists ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.wishlists FORCE ROW LEVEL SECURITY;
ALTER TABLE app.wishlist_stays ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.wishlist_stays FORCE ROW LEVEL SECURITY;
ALTER TABLE app.wishlist_imports ENABLE ROW LEVEL SECURITY;
ALTER TABLE app.wishlist_imports FORCE ROW LEVEL SECURITY;

CREATE POLICY wishlists_select ON app.wishlists
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id());

CREATE POLICY wishlists_insert ON app.wishlists
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id());

CREATE POLICY wishlists_update ON app.wishlists
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id())
    WITH CHECK (account_id = app.current_user_id());

CREATE POLICY wishlists_delete ON app.wishlists
    FOR DELETE TO __APP_ROLE__
    USING (account_id = app.current_user_id());

CREATE POLICY wishlist_stays_select ON app.wishlist_stays
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id());

CREATE POLICY wishlist_stays_insert ON app.wishlist_stays
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id());

CREATE POLICY wishlist_stays_delete ON app.wishlist_stays
    FOR DELETE TO __APP_ROLE__
    USING (account_id = app.current_user_id());

CREATE POLICY wishlist_imports_select ON app.wishlist_imports
    FOR SELECT TO __APP_ROLE__
    USING (account_id = app.current_user_id());

CREATE POLICY wishlist_imports_insert ON app.wishlist_imports
    FOR INSERT TO __APP_ROLE__
    WITH CHECK (account_id = app.current_user_id());

CREATE POLICY wishlists_erasure_select ON app.wishlists
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY wishlists_erasure_delete ON app.wishlists
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY wishlist_imports_erasure_select ON app.wishlist_imports
    FOR SELECT TO __MIGRATOR_ROLE__
    USING (true);

CREATE POLICY wishlist_imports_erasure_delete ON app.wishlist_imports
    FOR DELETE TO __MIGRATOR_ROLE__
    USING (true);

GRANT SELECT, INSERT, DELETE ON app.wishlists TO __APP_ROLE__;
GRANT UPDATE (name) ON app.wishlists TO __APP_ROLE__;
GRANT SELECT, INSERT, DELETE ON app.wishlist_stays TO __APP_ROLE__;
GRANT SELECT, INSERT ON app.wishlist_imports TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.listing_exists(target uuid)
RETURNS boolean
LANGUAGE sql
STABLE
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
    SELECT EXISTS (SELECT 1 FROM app.listings l WHERE l.id = target)
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.listing_exists(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION app.listing_exists(uuid) TO __APP_ROLE__;

-- +goose StatementBegin
CREATE FUNCTION app.take_turn_writing_wishlists()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('wishlists:' || COALESCE(app.current_user_id()::text, ''), 0));
    IF app.account_is_deleted(app.current_user_id()) THEN
        RAISE EXCEPTION 'account is deleted' USING ERRCODE = 'restrict_violation';
    END IF;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.limit_wishlists()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.wishlists w
        WHERE w.account_id IN (SELECT a.account_id FROM added a)
        GROUP BY w.account_id HAVING count(*) > 100
    ) THEN
        RAISE EXCEPTION 'too many wishlists' USING ERRCODE = 'check_violation', CONSTRAINT = 'wishlists_per_account';
    END IF;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.limit_wishlist_stays()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.wishlist_stays s
        WHERE (s.account_id, s.wishlist_id) IN (SELECT a.account_id, a.wishlist_id FROM added a)
        GROUP BY s.account_id, s.wishlist_id HAVING count(*) > 500
    ) THEN
        RAISE EXCEPTION 'wishlist is full' USING ERRCODE = 'check_violation', CONSTRAINT = 'wishlist_stays_per_wishlist';
    END IF;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.limit_wishlist_imports()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog
AS $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM app.wishlist_imports i
        WHERE i.account_id IN (SELECT a.account_id FROM added a)
        GROUP BY i.account_id HAVING count(*) > 1000
    ) THEN
        RAISE EXCEPTION 'too many imported wishlists' USING ERRCODE = 'check_violation', CONSTRAINT = 'wishlist_imports_per_account';
    END IF;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

-- +goose StatementBegin
CREATE FUNCTION app.erase_wishlists_of_deleted_account()
RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog
AS $$
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('wishlists:' || NEW.account_id::text, 0));
    DELETE FROM app.wishlists WHERE account_id = NEW.account_id;
    DELETE FROM app.wishlist_imports WHERE account_id = NEW.account_id;
    RETURN NULL;
END
$$;
-- +goose StatementEnd

REVOKE ALL ON FUNCTION app.take_turn_writing_wishlists() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.limit_wishlists() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.limit_wishlist_stays() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.limit_wishlist_imports() FROM PUBLIC;
REVOKE ALL ON FUNCTION app.erase_wishlists_of_deleted_account() FROM PUBLIC;

CREATE TRIGGER wishlists_take_turn
    BEFORE INSERT ON app.wishlists
    FOR EACH STATEMENT EXECUTE FUNCTION app.take_turn_writing_wishlists();

CREATE TRIGGER wishlist_stays_take_turn
    BEFORE INSERT ON app.wishlist_stays
    FOR EACH STATEMENT EXECUTE FUNCTION app.take_turn_writing_wishlists();

CREATE TRIGGER wishlist_imports_take_turn
    BEFORE INSERT ON app.wishlist_imports
    FOR EACH STATEMENT EXECUTE FUNCTION app.take_turn_writing_wishlists();

CREATE TRIGGER wishlists_limit
    AFTER INSERT ON app.wishlists
    REFERENCING NEW TABLE AS added
    FOR EACH STATEMENT EXECUTE FUNCTION app.limit_wishlists();

CREATE TRIGGER wishlist_stays_limit
    AFTER INSERT ON app.wishlist_stays
    REFERENCING NEW TABLE AS added
    FOR EACH STATEMENT EXECUTE FUNCTION app.limit_wishlist_stays();

CREATE TRIGGER wishlist_imports_limit
    AFTER INSERT ON app.wishlist_imports
    REFERENCING NEW TABLE AS added
    FOR EACH STATEMENT EXECUTE FUNCTION app.limit_wishlist_imports();

CREATE TRIGGER account_deletions_erase_wishlists
    AFTER INSERT ON app.account_deletions
    FOR EACH ROW EXECUTE FUNCTION app.erase_wishlists_of_deleted_account();

-- +goose Down

DROP TRIGGER account_deletions_erase_wishlists ON app.account_deletions;
DROP TABLE app.wishlist_imports;
DROP TABLE app.wishlist_stays;
DROP TABLE app.wishlists;
DROP FUNCTION app.erase_wishlists_of_deleted_account();
DROP FUNCTION app.limit_wishlist_imports();
DROP FUNCTION app.limit_wishlist_stays();
DROP FUNCTION app.limit_wishlists();
DROP FUNCTION app.take_turn_writing_wishlists();
DROP FUNCTION app.listing_exists(uuid);
