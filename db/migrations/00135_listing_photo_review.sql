-- +goose Up

ALTER TABLE app.listing_photos DROP CONSTRAINT listing_photos_screening_check;
ALTER TABLE app.listing_photos ADD CONSTRAINT listing_photos_screening_check
    CHECK (screening IN ('pending', 'passed', 'refused', 'review'));

CREATE INDEX listing_photos_review_idx ON app.listing_photos (listing_id) WHERE screening = 'review';

CREATE POLICY listing_photos_team_review ON app.listing_photos
    FOR UPDATE TO __APP_ROLE__
    USING (
        app.is_admin() AND screening = 'review'
        AND EXISTS (SELECT 1 FROM app.listings l WHERE l.id = listing_id AND l.host_id <> app.current_user_id())
    )
    WITH CHECK (app.is_admin() AND screening IN ('passed', 'refused'));

-- +goose Down

DROP POLICY listing_photos_team_review ON app.listing_photos;
DROP INDEX app.listing_photos_review_idx;
UPDATE app.listing_photos SET screening = 'pending' WHERE screening = 'review';
ALTER TABLE app.listing_photos DROP CONSTRAINT listing_photos_screening_check;
ALTER TABLE app.listing_photos ADD CONSTRAINT listing_photos_screening_check
    CHECK (screening IN ('pending', 'passed', 'refused'));
