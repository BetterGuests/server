-- +goose Up

ALTER TABLE app.listing_photos NO FORCE ROW LEVEL SECURITY;
UPDATE app.listing_photos SET screening = 'pending', refusal = NULL
WHERE screening = 'refused' AND refusal = 'it advertises contact or payment details'
  AND object_key NOT LIKE '%.sized.jpg';
ALTER TABLE app.listing_photos FORCE ROW LEVEL SECURITY;

-- +goose Down

SELECT 1;
