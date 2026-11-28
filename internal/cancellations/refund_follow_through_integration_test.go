package cancellations_test

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/cashback"
	"github.com/BetterGuests/BetterGuests-Server/internal/payments"
	"github.com/BetterGuests/BetterGuests-Server/internal/settlements"
	"github.com/google/uuid"
)

type noReversal struct{}

func (noReversal) Reverse(context.Context, settlements.ReversalRequest) (string, error) {
	return "", errors.New("not used")
}

func (w *world) reviewer() (uuid.UUID, *settlements.SettlementReviewService) {
	w.t.Helper()
	admin := w.account()
	w.sql(`INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, admin, admin.String()+"@example.test")
	return admin, settlements.NewSettlementReviewService(settlements.NewPostgresSettlementStore(w.pool), noReversal{})
}

func TestOnlyAnUninvolvedAdminMarksAFailedRefundAsSent(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	admin, review := w.reviewer()
	booking, guest := w.book(20, "confirmed")
	if _, err := w.service.Cancel(w.ctx, guest, booking, 40000); err != nil {
		t.Fatal(err)
	}
	refundID := "re_" + uuid.NewString()
	w.sql(`UPDATE app.booking_cancellations SET stripe_refund_id = $2 WHERE booking_id = $1`, booking, refundID)
	if _, err := payments.NewPostgresPaymentStore(w.pool).RecordRefund(w.ctx, payments.RefundNotice{
		ID: refundID, IntentID: w.intentFor(booking), Status: "failed", Source: payments.RefundSourceCancellation, AmountCents: 40000}); err != nil {
		t.Fatal(err)
	}
	listed := func() bool {
		found, err := review.FailedRefunds(w.ctx, admin)
		if err != nil {
			t.Fatal(err)
		}
		for _, item := range found {
			if item.ID == refundID {
				return item.CanResolve && item.AmountCents == 40000
			}
		}
		return false
	}
	if !listed() {
		t.Fatal("the failed refund is not listed")
	}
	if err := review.ResolveFailedRefund(w.ctx, guest, refundID, "bank transfer"); !errors.Is(err, settlements.ErrNotAdmin) {
		t.Fatalf("guest resolved their own refund: %v", err)
	}
	if err := review.ResolveFailedRefund(w.ctx, admin, refundID, "  "); !errors.Is(err, settlements.ErrNoteRequired) {
		t.Fatalf("resolved without a note: %v", err)
	}
	if err := review.ResolveFailedRefund(w.ctx, admin, refundID, "Sent by bank transfer"); err != nil {
		t.Fatal(err)
	}
	if err := review.ResolveFailedRefund(w.ctx, admin, refundID, "again"); !errors.Is(err, settlements.ErrCannotResolve) {
		t.Fatalf("resolved twice: %v", err)
	}
	options, err := w.service.Options(w.ctx, guest, booking)
	if err != nil || options.Cancellation.RefundStatus != cancellations.RefundReturned || listed() {
		t.Fatalf("options = %+v, error = %v", options.Cancellation, err)
	}
}

func TestCashBackShowsAsSentOnlyOnceStripeConfirmsIt(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	admin, review := w.reviewer()
	booking, guest := w.book(30, "confirmed")
	refundID := "re_" + uuid.NewString()
	w.sql(`INSERT INTO app.booking_settlements (id, booking_id, guest_id, host_id, fee_cents, cashback_cents, refund_due_cents, payout_cents, stripe_refund_id, status)
	       VALUES ($1, $2, $3, $4, 3230, 5000, 5000, 31770, $5, 'settled')`, uuid.New(), booking, guest, w.host, refundID)
	money := cashback.NewPostgresCashbackStore(w.pool)
	store := payments.NewPostgresPaymentStore(w.pool)
	expect := func(step, status string, cents int) {
		t.Helper()
		state, err := money.Settlement(w.ctx, guest, booking)
		if err != nil || state.RefundStatus != status || state.RefundedCents != cents {
			t.Fatalf("%s: state = %+v, error = %v", step, state, err)
		}
	}
	toCheck := func() bool {
		found, err := store.RefundsToCheck(w.ctx, 200)
		if err != nil {
			t.Fatal(err)
		}
		for _, sent := range found {
			if sent.ID == refundID {
				return sent.Source == payments.RefundSourceSettlement
			}
		}
		return false
	}
	record := func(status string) {
		t.Helper()
		if _, err := store.RecordRefund(w.ctx, payments.RefundNotice{
			ID: refundID, IntentID: w.intentFor(booking), Status: status, Source: payments.RefundSourceSettlement, AmountCents: 5000}); err != nil {
			t.Fatal(err)
		}
	}

	expect("just sent", "pending", 0)
	if !toCheck() {
		t.Fatal("an unchecked refund is not listed")
	}
	record("succeeded")
	expect("confirmed", "succeeded", 5000)
	if err := store.MarkRefundChecked(w.ctx, refundID); err != nil || toCheck() {
		t.Fatalf("checked again straight away: %v", err)
	}
	record("failed")
	expect("failed later", "failed", 0)
	record("succeeded")
	expect("a stale success", "failed", 0)
	if err := review.ResolveFailedRefund(w.ctx, admin, refundID, "Sent by bank transfer"); err != nil {
		t.Fatal(err)
	}
	expect("returned", "returned", 5000)
	if _, err := settlements.NewPostgresSettlementStore(w.pool).ListDue(w.ctx, time.Now().AddDate(0, 0, -30), time.Now().AddDate(0, 0, 60), 500); err != nil {
		t.Fatal(err)
	}
}
