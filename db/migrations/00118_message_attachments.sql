-- +goose Up

ALTER TABLE app.messages
    ADD COLUMN image_key text,
    ADD COLUMN sticker text CHECK (sticker IS NULL OR length(sticker) BETWEEN 1 AND 40),
    DROP CONSTRAINT messages_body_check,
    ADD CONSTRAINT messages_body_check CHECK (
        length(body) <= 4000
        AND (image_key IS NOT NULL OR sticker IS NOT NULL OR length(btrim(body)) >= 1)
    );

CREATE UNIQUE INDEX messages_image_key_idx ON app.messages (image_key) WHERE image_key IS NOT NULL;

-- +goose Down

DELETE FROM app.messages WHERE length(btrim(body)) = 0;
DROP INDEX app.messages_image_key_idx;
ALTER TABLE app.messages
    DROP CONSTRAINT messages_body_check,
    ADD CONSTRAINT messages_body_check CHECK (length(btrim(body)) BETWEEN 1 AND 4000),
    DROP COLUMN image_key,
    DROP COLUMN sticker;
