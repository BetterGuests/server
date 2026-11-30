-- +goose Up
CREATE POLICY guest_reviews_select_conversation_host ON app.guest_reviews
    FOR SELECT TO __APP_ROLE__
    USING (
        published_at IS NOT NULL
        AND EXISTS (
            SELECT 1 FROM app.conversations c
            WHERE c.guest_id = guest_reviews.guest_id AND c.host_id = app.current_user_id()
        )
    );

-- +goose Down
DROP POLICY guest_reviews_select_conversation_host ON app.guest_reviews;
