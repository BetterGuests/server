-- +goose Up
-- Indexes for the five foreign keys that had none (README rule 3). Without
-- them, deleting a listing scans every notification (ON DELETE CASCADE), and
-- deleting an account scans the reviewer columns below.
CREATE INDEX notifications_listing_id_idx ON app.notifications (listing_id);
CREATE INDEX identity_verifications_reviewed_by_idx ON app.identity_verifications (reviewed_by);
CREATE INDEX property_proofs_reviewed_by_idx ON app.property_proofs (reviewed_by);
CREATE INDEX listing_suspensions_lifted_by_idx ON app.listing_suspensions (lifted_by);
CREATE INDEX stay_reports_resolved_by_idx ON app.stay_reports (resolved_by);

-- +goose Down
DROP INDEX app.stay_reports_resolved_by_idx;
DROP INDEX app.listing_suspensions_lifted_by_idx;
DROP INDEX app.property_proofs_reviewed_by_idx;
DROP INDEX app.identity_verifications_reviewed_by_idx;
DROP INDEX app.notifications_listing_id_idx;
