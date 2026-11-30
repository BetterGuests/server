-- +goose Up

ALTER TABLE app.user_reports DROP CONSTRAINT user_reports_reason_fits_target;
ALTER TABLE app.user_reports ADD CONSTRAINT user_reports_reason_fits_target CHECK (
    (target = 'listing' AND reason IN ('inaccurate', 'not_real', 'scam', 'unsafe', 'offensive', 'other'))
    OR (target = 'host' AND reason IN ('scam', 'off_platform_payment', 'harassment', 'discrimination', 'unsafe', 'other'))
    OR (target = 'guest' AND reason IN ('property_damage', 'scam', 'off_platform_payment', 'harassment', 'discrimination', 'unsafe', 'other'))
);

-- +goose Down

ALTER TABLE app.user_reports DROP CONSTRAINT user_reports_reason_fits_target;
ALTER TABLE app.user_reports ADD CONSTRAINT user_reports_reason_fits_target CHECK (
    (target = 'listing' AND reason IN ('inaccurate', 'scam', 'unsafe', 'offensive', 'other'))
    OR (target = 'host' AND reason IN ('scam', 'off_platform_payment', 'harassment', 'discrimination', 'unsafe', 'other'))
    OR (target = 'guest' AND reason IN ('property_damage', 'scam', 'off_platform_payment', 'harassment', 'discrimination', 'unsafe', 'other'))
) NOT VALID;
