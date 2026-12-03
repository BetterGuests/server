-- +goose Up
ALTER TABLE app.listings DROP CONSTRAINT IF EXISTS listings_cleaning_fee_needs_chore;

-- +goose Down
ALTER TABLE app.listings
    ADD CONSTRAINT listings_cleaning_fee_needs_chore
        CHECK (
            refundable_cleaning_fee_cents = 0
            OR chore_plan IS NULL
            OR jsonb_path_exists(chore_plan, '$[*].chores[*].key')
        ) NOT VALID;
