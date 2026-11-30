package proofs

import (
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/notifications"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
)

const day = 24 * time.Hour

func (f fixture) pass(t *testing.T, accountID uuid.UUID, at time.Time) {
	t.Helper()
	dbtest.SignUp(t, f.ctx, f.pool, accountID)
	if err := verification.NewPostgresVerificationStore(f.pool).RecordPass(f.ctx, accountID, "native_"+uuid.NewString(), at); err != nil {
		t.Fatal(err)
	}
}

func (f fixture) verified(t *testing.T, accountID uuid.UUID) bool {
	t.Helper()
	_, current, err := verification.NewCurrentVerifier(verification.NewPostgresVerificationStore(f.pool)).CurrentVerificationID(f.ctx, accountID)
	if err != nil {
		t.Fatal(err)
	}
	return current
}

func (f fixture) published(t *testing.T) (uuid.UUID, uuid.UUID, uuid.UUID, uuid.UUID) {
	t.Helper()
	listing := f.draft(t, uuid.New())
	adminID := f.makeAdmin(t)
	proof := f.submit(t, listing)
	if err := f.proofs.Decide(f.ctx, adminID, proof.ID, Approve, ""); err != nil {
		t.Fatal(err)
	}
	if err := f.listings.PublishListing(f.ctx, listing.HostID, listing.ID); err != nil {
		t.Fatal(err)
	}
	return listing.HostID, listing.ID, proof.ID, adminID
}

func (f fixture) applyPauses(t *testing.T) {
	t.Helper()
	if err := verification.NewVerificationPauseService(verification.NewPostgresVerificationStore(f.pool)).RunOnce(f.ctx); err != nil {
		t.Fatal(err)
	}
}

func (f fixture) queueAlerts(t *testing.T) {
	t.Helper()
	if _, err := notifications.NewPostgresNotificationStore(f.pool).QueueTeamAlerts(f.ctx); err != nil {
		t.Fatal(err)
	}
}

func (f fixture) sweep(t *testing.T) {
	t.Helper()
	f.applyPauses(t)
	f.queueAlerts(t)
}

func (f fixture) paused(t *testing.T, listingID uuid.UUID) bool {
	t.Helper()
	var paused bool
	if err := f.super.QueryRow(f.ctx, `SELECT EXISTS (SELECT 1 FROM app.listing_suspensions WHERE listing_id = $1 AND lifted_at IS NULL)`, listingID).Scan(&paused); err != nil {
		t.Fatal(err)
	}
	return paused
}

func (f fixture) kinds(t *testing.T, accountID uuid.UUID) []string {
	t.Helper()
	var kinds []string
	if err := f.super.QueryRow(f.ctx, `SELECT coalesce(array_agg(kind ORDER BY kind), '{}') FROM app.notifications WHERE account_id = $1`, accountID).Scan(&kinds); err != nil {
		t.Fatal(err)
	}
	return kinds
}

func TestExpiredIDPausesAfterTheGracePeriodAndResumesOnReverification(t *testing.T) {
	f := newFixture(t)
	hostID, listingID, _, _ := f.published(t)
	now := time.Now().UTC().Truncate(time.Second)

	f.pass(t, hostID, now.Add(-340*day))
	f.sweep(t)
	if f.paused(t, listingID) || !slices.Contains(f.kinds(t, hostID), "id_expiring") {
		t.Fatalf("expected only a reminder: %v", f.kinds(t, hostID))
	}
	age := func(days int) {
		if _, err := f.super.Exec(f.ctx, `UPDATE app.identity_verifications SET last_event_at = now() - make_interval(days => $2) WHERE account_id = $1`, hostID, days); err != nil {
			t.Fatal(err)
		}
	}
	age(394)
	f.sweep(t)
	if f.paused(t, listingID) {
		t.Fatal("a listing must stay live during the grace period")
	}
	age(396)
	f.sweep(t)
	if !f.paused(t, listingID) {
		t.Fatal("a listing must pause after the grace period")
	}
	f.pass(t, hostID, now)
	f.sweep(t)
	if f.paused(t, listingID) {
		t.Fatal("re-verifying must resume the listing")
	}
}

func TestAdminRevokingAProofPausesTheListing(t *testing.T) {
	f := newFixture(t)
	hostID, listingID, proofID, adminID := f.published(t)

	if err := f.proofs.Revoke(f.ctx, hostID, proofID, "mine"); !errors.Is(err, ErrNotAdmin) {
		t.Fatalf("expected ErrNotAdmin, got %v", err)
	}
	if err := f.proofs.Revoke(f.ctx, adminID, proofID, "Lease has ended"); err != nil {
		t.Fatal(err)
	}
	if err := f.proofs.Revoke(f.ctx, adminID, proofID, "again"); !errors.Is(err, ErrNotApproved) {
		t.Fatalf("expected ErrNotApproved, got %v", err)
	}
	f.sweep(t)
	if !f.paused(t, listingID) {
		t.Fatal("a revoked proof must pause the listing")
	}
	again := f.submit(t, listings.Listing{ID: listingID, HostID: hostID})
	if err := f.proofs.Decide(f.ctx, adminID, again.ID, Approve, ""); err != nil {
		t.Fatal(err)
	}
	f.sweep(t)
	if f.paused(t, listingID) {
		t.Fatal("a newly approved proof must resume the listing")
	}
}

func TestTheAlertSweepLeavesPausingToTheHourlyJob(t *testing.T) {
	f := newFixture(t)
	hostID, listingID, _, _ := f.published(t)
	f.pass(t, hostID, time.Now().UTC().Add(-400*day))

	f.queueAlerts(t)
	if f.paused(t, listingID) {
		t.Fatal("the per-minute alert sweep must not pause listings")
	}
	f.applyPauses(t)
	if !f.paused(t, listingID) {
		t.Fatal("the pause job must pause a listing whose host ID expired past the grace period")
	}
	f.applyPauses(t)
	if !f.paused(t, listingID) {
		t.Fatal("running the pause job again must keep the listing paused")
	}
}

func TestDeletingIDDataEndsTheVerification(t *testing.T) {
	f := newFixture(t)
	accountID := uuid.New()

	f.pass(t, accountID, time.Now().UTC().Truncate(time.Second))
	if !f.verified(t, accountID) {
		t.Fatal("the account must be verified")
	}
	if _, err := verification.NewPostgresVerificationStore(f.pool).RequestDeletion(f.ctx, accountID); err != nil {
		t.Fatal(err)
	}
	if f.verified(t, accountID) {
		t.Fatal("deleting ID data must end the verification it backed")
	}
}

func (f fixture) rejected(t *testing.T) (listings.Listing, Proof, uuid.UUID) {
	t.Helper()
	listing := f.draft(t, uuid.New())
	adminID := f.makeAdmin(t)
	proof := f.submit(t, listing)
	if err := f.proofs.Decide(f.ctx, adminID, proof.ID, Reject, "The address does not match the listing."); err != nil {
		t.Fatal(err)
	}
	return listing, proof, adminID
}

func dueFile(t *testing.T, f fixture, proofID uuid.UUID) bool {
	t.Helper()
	due, err := NewPostgresProofStore(f.pool).FilesDueForDeletion(f.ctx, 500)
	if err != nil {
		t.Fatal(err)
	}
	return slices.ContainsFunc(due, func(file DueFile) bool { return file.ProofID == proofID })
}

func TestARejectedDocumentIsKeptThirtyDaysUnlessErased(t *testing.T) {
	f := newFixture(t)
	_, proof, adminID := f.rejected(t)

	if dueFile(t, f, proof.ID) {
		t.Fatal("a fresh rejection must keep its document")
	}
	items, err := f.proofs.ListRejected(f.ctx, adminID)
	if err != nil {
		t.Fatal(err)
	}
	index := slices.IndexFunc(items, func(item ReviewItem) bool { return item.ID == proof.ID })
	if index < 0 || items[index].DocumentURL == "" || items[index].Erasing || items[index].Withdrawn {
		t.Fatalf("rejected list = %+v", items)
	}
	if err := f.proofs.Erase(f.ctx, adminID, proof.ID); err != nil {
		t.Fatal(err)
	}
	if !dueFile(t, f, proof.ID) {
		t.Fatal("erasing must queue the document for deletion")
	}
	if err := f.proofs.Overturn(f.ctx, adminID, proof.ID, "Looked again"); !errors.Is(err, ErrDocumentErased) {
		t.Fatalf("an erased document cannot be approved, got %v", err)
	}
	if _, err := f.super.Exec(f.ctx, `UPDATE app.property_proofs SET file_erase_requested_at = NULL, reviewed_at = now() - interval '31 days' WHERE id = $1`, proof.ID); err != nil {
		t.Fatal(err)
	}
	if !dueFile(t, f, proof.ID) {
		t.Fatal("a rejection older than 30 days must lose its document")
	}
}

func TestARejectedDocumentCanBeApprovedLaterWithANote(t *testing.T) {
	f := newFixture(t)
	listing, proof, adminID := f.rejected(t)

	if err := f.proofs.Overturn(f.ctx, adminID, proof.ID, "  "); !errors.Is(err, ErrNoteRequired) {
		t.Fatalf("a note is required, got %v", err)
	}
	if err := f.proofs.Overturn(f.ctx, adminID, proof.ID, "The unit number was on page two."); err != nil {
		t.Fatal(err)
	}
	latest, _, err := NewPostgresProofStore(f.pool).Latest(f.ctx, listing.HostID, listing.ID)
	if err != nil || latest.Status != Approved || latest.RejectionReason != "" {
		t.Fatalf("latest = %+v, err = %v", latest, err)
	}
	approved, err := f.proofs.ListApproved(f.ctx, adminID)
	if err != nil {
		t.Fatal(err)
	}
	index := slices.IndexFunc(approved, func(item ReviewItem) bool { return item.ID == proof.ID })
	if index < 0 || approved[index].OverturnNote != "The unit number was on page two." {
		t.Fatalf("approved = %+v", approved)
	}
}

func TestAnOldRejectedDocumentCannotBeApprovedOverANewerOne(t *testing.T) {
	f := newFixture(t)
	listing, proof, adminID := f.rejected(t)

	f.submit(t, listing)
	if err := f.proofs.Overturn(f.ctx, adminID, proof.ID, "late"); !errors.Is(err, ErrSuperseded) {
		t.Fatalf("got %v", err)
	}
}
