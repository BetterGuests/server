-- +goose Up
-- These update policies checked only the owner column, so an owner could
-- point a row at something they don't own by changing its key or copied
-- columns (for example, move an arrival guide onto another host's listing).
-- Each WITH CHECK now repeats the source check its insert policy already has.

DROP POLICY listing_arrival_guides_update ON app.listing_arrival_guides;
CREATE POLICY listing_arrival_guides_update ON app.listing_arrival_guides
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id())
    WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.listings l
            WHERE l.id = listing_arrival_guides.listing_id AND l.host_id = app.current_user_id()
        )
    );

DROP POLICY booking_settlements_update ON app.booking_settlements;
CREATE POLICY booking_settlements_update ON app.booking_settlements
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id() AND status <> 'settled')
    WITH CHECK (
        host_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = booking_settlements.booking_id
              AND b.guest_id = booking_settlements.guest_id
              AND l.host_id = app.current_user_id()
        )
    );

DROP POLICY identity_names_update ON app.identity_names;
CREATE POLICY identity_names_update ON app.identity_names
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id())
    WITH CHECK (
        account_id = app.current_user_id()
        AND EXISTS (
            SELECT 1 FROM app.identity_verifications v
            WHERE v.id = identity_names.verification_id AND v.account_id = app.current_user_id()
        )
    );

DROP POLICY booking_bundle_refunds_update ON app.booking_bundle_refunds;
CREATE POLICY booking_bundle_refunds_update ON app.booking_bundle_refunds
    FOR UPDATE TO __APP_ROLE__
    USING (
        EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = booking_bundle_refunds.booking_id AND l.host_id = app.current_user_id()
        )
    )
    WITH CHECK (
        EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = booking_bundle_refunds.booking_id
              AND b.guest_id = booking_bundle_refunds.guest_id
              AND l.host_id = app.current_user_id()
        )
    );

-- +goose Down
DROP POLICY booking_bundle_refunds_update ON app.booking_bundle_refunds;
CREATE POLICY booking_bundle_refunds_update ON app.booking_bundle_refunds
    FOR UPDATE TO __APP_ROLE__
    USING (
        EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = booking_bundle_refunds.booking_id AND l.host_id = app.current_user_id()
        )
    )
    WITH CHECK (
        EXISTS (
            SELECT 1 FROM app.bookings b
            JOIN app.listings l ON l.id = b.listing_id
            WHERE b.id = booking_bundle_refunds.booking_id AND l.host_id = app.current_user_id()
        )
    );

DROP POLICY identity_names_update ON app.identity_names;
CREATE POLICY identity_names_update ON app.identity_names
    FOR UPDATE TO __APP_ROLE__
    USING (account_id = app.current_user_id())
    WITH CHECK (account_id = app.current_user_id());

DROP POLICY booking_settlements_update ON app.booking_settlements;
CREATE POLICY booking_settlements_update ON app.booking_settlements
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id() AND status <> 'settled')
    WITH CHECK (host_id = app.current_user_id());

DROP POLICY listing_arrival_guides_update ON app.listing_arrival_guides;
CREATE POLICY listing_arrival_guides_update ON app.listing_arrival_guides
    FOR UPDATE TO __APP_ROLE__
    USING (host_id = app.current_user_id())
    WITH CHECK (host_id = app.current_user_id());
