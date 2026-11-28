package cancellations_test

import (
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/payments"
	"github.com/google/uuid"
)

func (w *world) intentFor(booking uuid.UUID) string {
	w.t.Helper()
	var intent string
	if err := w.admin.QueryRow(w.ctx, `SELECT stripe_payment_intent_id FROM app.payments WHERE booking_id = $1`, booking).Scan(&intent); err != nil {
		w.t.Fatal(err)
	}
	return intent
}

func (w *world) count(query string, args ...any) int {
	w.t.Helper()
	var count int
	if err := w.admin.QueryRow(w.ctx, query, args...).Scan(&count); err != nil {
		w.t.Fatal(err)
	}
	return count
}

func (w *world) teamMember() {
	w.t.Helper()
	admin := w.account()
	w.sql(`INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, admin, admin.String()+"@example.test")
}

func TestARefundThatFailsLaterIsShownAsFailedAndStaysThatWay(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	w.teamMember()
	booking, guest := w.book(20, "confirmed")
	if _, err := w.service.Cancel(w.ctx, guest, booking, 40000); err != nil {
		t.Fatal(err)
	}
	store := payments.NewPostgresPaymentStore(w.pool)
	notice := payments.RefundNotice{ID: "re_" + uuid.NewString(), IntentID: w.intentFor(booking), Status: "failed", Source: payments.RefundSourceCancellation, AmountCents: 40000}
	w.sql(`UPDATE app.booking_cancellations SET stripe_refund_id = $2 WHERE booking_id = $1`, booking, notice.ID)

	for _, status := range []string{"failed", "succeeded", "failed"} {
		notice.Status = status
		if matched, err := store.RecordRefund(w.ctx, notice); err != nil || !matched {
			t.Fatalf("record %s: matched = %v, error = %v", status, matched, err)
		}
	}

	options, err := w.service.Options(w.ctx, guest, booking)
	if err != nil || options.Cancellation.RefundStatus != cancellations.RefundFailed {
		t.Fatalf("options = %+v, error = %v", options.Cancellation, err)
	}
	if alerts := w.count(`SELECT count(*) FROM app.notifications WHERE booking_id = $1 AND kind = 'refund_failed' AND account_id IN (SELECT account_id FROM app.admin_accounts)`, booking); alerts == 0 {
		t.Fatal("the team was not told")
	}
}

func TestAPendingRefundIsConfirmedByItsEvent(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	booking, guest := w.book(30, "confirmed")
	if _, err := w.service.Cancel(w.ctx, guest, booking, 40000); err != nil {
		t.Fatal(err)
	}
	w.sql(`UPDATE app.booking_cancellations SET refund_status = 'pending', stripe_refund_id = NULL WHERE booking_id = $1`, booking)

	_, err := payments.NewPostgresPaymentStore(w.pool).RecordRefund(w.ctx, payments.RefundNotice{
		ID: "re_" + uuid.NewString(), IntentID: w.intentFor(booking), Status: "succeeded", Source: payments.RefundSourceCancellation, AmountCents: 40000})

	if err != nil || w.count(`SELECT count(*) FROM app.booking_cancellations WHERE booking_id = $1 AND refund_status = 'succeeded'`, booking) != 1 {
		t.Fatalf("not confirmed: %v", err)
	}
}

func TestARefundMadeInStripeAlertsTheTeamAndOursDoesNot(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	w.teamMember()
	booking, _ := w.book(40, "confirmed")
	store := payments.NewPostgresPaymentStore(w.pool)
	notice := payments.RefundNotice{ID: "re_" + uuid.NewString(), IntentID: w.intentFor(booking), Status: "succeeded", Source: payments.RefundSourceSettlement, AmountCents: 5000}
	alerts := func() int {
		return w.count(`SELECT count(*) FROM app.notifications WHERE booking_id = $1 AND kind = 'refund_outside_app'`, booking)
	}

	if _, err := store.RecordRefund(w.ctx, notice); err != nil || alerts() != 0 {
		t.Fatalf("our own refund alerted: %v", err)
	}
	notice.ID, notice.Source = "re_"+uuid.NewString(), ""
	for range 2 {
		if _, err := store.RecordRefund(w.ctx, notice); err != nil {
			t.Fatal(err)
		}
	}
	if alerts() == 0 || alerts() > w.count(`SELECT count(*) FROM app.admin_accounts`) {
		t.Fatalf("alerts = %d", alerts())
	}
	notice.IntentID = "pi_unknown"
	if matched, err := store.RecordRefund(w.ctx, notice); err != nil || matched {
		t.Fatalf("unknown payment matched = %v, error = %v", matched, err)
	}
}

func TestOnlyUndecidedPaymentsOfLiveBookingsAreRechecked(t *testing.T) {
	w := newWorldAwayFromThePhoenixRankings(t)
	waiting, guest := w.book(50, "requested")
	intent := "pi_" + uuid.NewString()
	w.sql(`INSERT INTO app.payments (id, booking_id, guest_id, host_id, stripe_payment_intent_id, amount_cents, currency, status, updated_at)
	       VALUES ($1, $2, $3, $4, $5, 40000, 'usd', 'pending', now() - interval '1 hour')`, uuid.New(), waiting, guest, w.host, intent)
	paid, _ := w.book(60, "confirmed")
	store := payments.NewPostgresPaymentStore(w.pool)
	listed := func() map[uuid.UUID]bool {
		found, err := store.UnconfirmedPayments(w.ctx, 200)
		if err != nil {
			t.Fatal(err)
		}
		bookings := map[uuid.UUID]bool{}
		for _, payment := range found {
			bookings[payment.BookingID] = true
		}
		return bookings
	}

	if first := listed(); !first[waiting] || first[paid] {
		t.Fatalf("listed = %v", first)
	}
	if err := store.MarkPaymentRechecked(w.ctx, intent); err != nil {
		t.Fatal(err)
	}
	if listed()[waiting] {
		t.Fatal("rechecked again straight away")
	}
}
