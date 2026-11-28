package cancellations_test

import (
	"errors"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/payments"
	"github.com/google/uuid"
)

func TestAChargeIsStrandedOnlyWhenNoCancellationAccountsForIt(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	store := payments.NewPostgresPaymentStore(w.pool)
	stranded := func(booking, guest uuid.UUID) bool {
		t.Helper()
		found, err := store.ChargeStranded(w.ctx, guest, booking, w.intentFor(booking))
		if err != nil {
			t.Fatal(err)
		}
		return found
	}

	live, liveGuest := w.book(60, "confirmed")
	if stranded(live, liveGuest) {
		t.Fatal("a confirmed booking keeps its money")
	}

	refunded, refundedGuest := w.book(70, "confirmed")
	if _, err := w.service.Cancel(w.ctx, refundedGuest, refunded, 40000); err != nil {
		t.Fatal(err)
	}
	if stranded(refunded, refundedGuest) {
		t.Fatal("a cancellation that counted the money decides the refund")
	}

	for startsIn, status := range map[int]string{80: "cancelled", 90: "declined"} {
		booking, guest := w.book(startsIn, "confirmed")
		w.sql(`UPDATE app.bookings SET status = $2 WHERE id = $1`, booking, status)
		if !stranded(booking, guest) {
			t.Fatalf("a charge on a %s booking must be returned", status)
		}
	}
}

func TestAFinishedPaymentIsNeverReplaced(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	booking, guest := w.book(100, "confirmed")
	store := payments.NewPostgresPaymentStore(w.pool)
	existing, found, err := store.ExistingPayment(w.ctx, guest, booking)
	if err != nil || !found {
		t.Fatalf("existing: %v", err)
	}
	replacement := existing
	replacement.ID, replacement.StripePaymentIntentID, replacement.Status = uuid.New(), "pi_"+uuid.NewString(), payments.StatusPending
	replacement.CreatedAt, replacement.UpdatedAt = time.Now(), time.Now()
	if err := w.admin.QueryRow(w.ctx, `SELECT host_id FROM app.payments WHERE booking_id = $1`, booking).Scan(&replacement.HostID); err != nil {
		t.Fatal(err)
	}

	if err := store.CreatePayment(w.ctx, replacement); !errors.Is(err, payments.ErrAlreadyPaid) {
		t.Fatalf("error = %v", err)
	}
}
