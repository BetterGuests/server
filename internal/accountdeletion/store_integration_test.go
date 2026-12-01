package accountdeletion_test

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type outside struct{ removed []string }

func (o *outside) SignIn(context.Context, string) (accountdeletion.SignIn, error) {
	return accountdeletion.SignIn{CanDelete: true, Emails: []string{"gone@example.test"}}, nil
}

func (o *outside) RemoveSignIn(_ context.Context, clerkUserID string) error {
	o.removed = append(o.removed, clerkUserID)
	return nil
}

func (o *outside) CanBePaid(context.Context, uuid.UUID) (bool, error) { return false, nil }

func (o *outside) DeleteIDData(context.Context, uuid.UUID) error { return nil }

func (o *outside) Refund(context.Context, cancellations.PendingRefund) (cancellations.RefundResult, error) {
	return cancellations.RefundResult{ID: "re_" + uuid.NewString(), Status: cancellations.RefundSucceeded}, nil
}

func (o *outside) Release(context.Context, uuid.UUID, uuid.UUID) error { return nil }

func (o *outside) Publish(uuid.UUID, string, any) {}

func (o *outside) Disconnect(uuid.UUID) {}

type world struct {
	t         *testing.T
	ctx       context.Context
	pool      *pgxpool.Pool
	superuser *pgx.Conn
	store     *accountdeletion.PostgresAccountDeletionStore
	service   *accountdeletion.AccountDeletionService
	bookings  *bookings.BookingService
	outside   *outside
	host      uuid.UUID
	listing   uuid.UUID
}

func (w *world) sql(statement string, args ...any) {
	w.t.Helper()
	if _, err := w.superuser.Exec(w.ctx, statement, args...); err != nil {
		w.t.Fatal(err)
	}
}

func (w *world) text(query string, args ...any) string {
	w.t.Helper()
	var value string
	if err := w.superuser.QueryRow(w.ctx, query, args...).Scan(&value); err != nil {
		w.t.Fatal(err)
	}
	return value
}

func newWorld(t *testing.T) *world {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	superuser, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = superuser.Close(context.Background()) })

	w := &world{t: t, ctx: ctx, pool: pool, superuser: superuser, outside: &outside{}}
	w.host = dbtest.SignedUpAccount(t, ctx, pool)
	w.sql(`INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Hana Host')`, w.host)
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, w.host, listings.CreateListingInput{
		Title: "Leaving House", Description: "A complete listing used by the deletion integration test.",
		Address: listings.Address{Line1: "1 Gone Way " + dbtest.UniqueStreetCode(), City: "Goneville", CountryCode: "US", Latitude: 33.4512, Longitude: -112.1234},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	w.listing = listing.ID
	w.sql(`UPDATE app.listings SET status = 'published' WHERE id = $1`, listing.ID)
	w.store = accountdeletion.NewPostgresAccountDeletionStore(pool)
	w.bookings = bookings.NewBookingService(bookings.NewPostgresBookingStore(pool))
	w.service = accountdeletion.NewAccountDeletionService(accountdeletion.Dependencies{
		Store:     w.store,
		SignIns:   w.outside,
		Canceller: cancellations.NewCancellationService(cancellations.NewPostgresCancellationStore(pool), w.outside, w.outside, w.outside),
		Payouts:   w.outside, IDData: w.outside, Disconnector: w.outside,
	})
	return w
}

func (w *world) request(startsIn int) (uuid.UUID, uuid.UUID, error) {
	guest := dbtest.SignedUpAccount(w.t, w.ctx, w.pool)
	start := time.Now().UTC().AddDate(0, 0, startsIn)
	booking, err := w.bookings.CreateBooking(w.ctx, guest, bookings.CreateBookingInput{
		ListingID: w.listing, StartsOn: start, EndsOn: start.AddDate(0, 0, 2),
	})
	return booking.ID, guest, err
}

func (w *world) book(startsIn int, status, payment string) (uuid.UUID, uuid.UUID) {
	w.t.Helper()
	booking, guest, err := w.request(startsIn)
	if err != nil {
		w.t.Fatal(err)
	}
	w.sql(`UPDATE app.bookings SET status = $2 WHERE id = $1`, booking, status)
	w.sql(`INSERT INTO app.payments (id, booking_id, guest_id, host_id, stripe_payment_intent_id, amount_cents, currency, status)
	       VALUES ($1, $2, $3, $4, $5, 40000, 'usd', $6)`, uuid.New(), booking, guest, w.host, "pi_"+uuid.NewString(), payment)
	return booking, guest
}

func TestAGuestWithAnUnfinishedPaymentCannotDelete(t *testing.T) {
	w := newWorld(t)
	_, guest := w.book(20, "requested", "pending")
	preview, err := w.service.Delete(w.ctx, guest)
	if !errors.Is(err, accountdeletion.ErrBlocked) || len(preview.Blockers) != 1 || preview.Blockers[0].Reason != accountdeletion.ReasonPaymentOpen {
		t.Fatalf("preview = %+v err = %v", preview, err)
	}
	if err := w.store.DeleteData(w.ctx, guest, nil); !errors.Is(err, accountdeletion.ErrBlocked) {
		t.Fatalf("the database must refuse too: %v", err)
	}
}

func TestAHostOwedForAStayWithNoPayoutSetupCannotDelete(t *testing.T) {
	w := newWorld(t)
	booking, _ := w.book(20, "confirmed", "succeeded")
	w.sql(`UPDATE app.bookings SET starts_on = CURRENT_DATE - 9, ends_on = CURRENT_DATE - 7 WHERE id = $1`, booking)
	preview, err := w.service.Delete(w.ctx, w.host)
	if !errors.Is(err, accountdeletion.ErrBlocked) || len(preview.Blockers) != 1 || preview.Blockers[0].Reason != accountdeletion.ReasonPayoutOwed {
		t.Fatalf("preview = %+v err = %v", preview, err)
	}
}

func TestDeletingAHostRefundsStaysAheadRemovesPersonalDataAndKeepsMoneyRecords(t *testing.T) {
	w := newWorld(t)
	ahead, _ := w.book(20, "confirmed", "succeeded")
	w.sql(`INSERT INTO app.host_payout_accounts (account_id, stripe_account_id) VALUES ($1, $2)`, w.host, "acct_"+uuid.NewString())
	w.sql(`INSERT INTO app.listing_photos (id, listing_id, object_key, position) VALUES ($1, $2, $3, 0)`, uuid.New(), w.listing, "listings/"+uuid.NewString())
	w.sql(`UPDATE app.accounts SET banner_key = $2 WHERE id = $1`, w.host, "banners/"+uuid.NewString())
	w.sql(`INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, '1990-01-01')`, w.host)
	w.sql(`INSERT INTO app.waitlist_signups (id, email, country) VALUES ($1, 'gone@example.test', 'US')`, uuid.New())

	w.sql(`INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by, lifted_at, lifted_by)
	       VALUES ($1, $2, 'An earlier pause', 'team', now(), $2)`, w.listing, w.host)

	if _, err := w.service.Delete(w.ctx, w.host); err != nil {
		t.Fatal(err)
	}

	checks := map[string]string{
		`SELECT status || ' ' || (SELECT refund_cents::text FROM app.booking_cancellations WHERE booking_id = b.id) FROM app.bookings b WHERE id = '` + ahead.String() + `'`: "cancelled 40000",
		`SELECT display_name FROM app.account_names WHERE account_id = '` + w.host.String() + `'`:                                                                            "Deleted user",
		`SELECT host_name || '/' || (address_line1 <> '')::text FROM app.listings WHERE id = '` + w.listing.String() + `'`:                                                   "Deleted user/true",
		`SELECT app.listing_taken_down('` + w.listing.String() + `')::text`:                                                                                                  "true",
		`SELECT count(*)::text FROM app.listing_photos WHERE listing_id = '` + w.listing.String() + `'`:                                                                      "0",
		`SELECT count(*)::text FROM app.released_documents WHERE host_id = '` + w.host.String() + `'`:                                                                        "2",
		`SELECT count(*)::text FROM app.age_confirmations WHERE account_id = '` + w.host.String() + `'`:                                                                      "0",
		`SELECT count(*)::text FROM app.waitlist_signups WHERE lower(email::text) = 'gone@example.test'`:                                                                     "0",
		`SELECT count(*)::text FROM app.payments WHERE host_id = '` + w.host.String() + `'`:                                                                                  "1",
		`SELECT count(*)::text FROM app.host_payout_accounts WHERE account_id = '` + w.host.String() + `'`:                                                                   "1",
		`SELECT (signin_removed_at IS NOT NULL)::text FROM app.account_deletions WHERE account_id = '` + w.host.String() + `'`:                                               "true",
	}
	for query, want := range checks {
		if got := w.text(query); got != want {
			t.Errorf("%s = %q, want %q", query, got, want)
		}
	}
	if deleted, err := w.store.IsDeleted(w.ctx, w.host); err != nil || !deleted {
		t.Fatalf("deleted = %v %v", deleted, err)
	}
	if len(w.outside.removed) != 1 {
		t.Fatalf("sign-ins removed = %v", w.outside.removed)
	}
	if _, _, err := w.request(40); !errors.Is(err, bookings.ErrListingPaused) {
		t.Fatalf("a new booking: %v", err)
	}
	if _, err := w.superuser.Exec(w.ctx, `UPDATE app.listing_suspensions SET lifted_at = now() WHERE listing_id = $1`, w.listing); err == nil {
		t.Fatal("a deleted host's listing must stay paused")
	}
	if err := w.service.FinishPending(w.ctx); err != nil {
		t.Fatal(err)
	}
}

func TestDeletingAGuestLeavesAPaidStayAndRemovesAHostlessListingAddress(t *testing.T) {
	w := newWorld(t)
	booking, guest := w.book(20, "confirmed", "succeeded")
	preview, err := w.service.Delete(w.ctx, guest)
	if err != nil || preview.TripsAhead != 1 {
		t.Fatalf("preview = %+v err = %v", preview, err)
	}
	if got := w.text(`SELECT status FROM app.bookings WHERE id = $1`, booking); got != "confirmed" {
		t.Fatalf("booking = %s", got)
	}

	unbooked := newWorld(t)
	if _, err := unbooked.service.Delete(unbooked.ctx, unbooked.host); err != nil {
		t.Fatal(err)
	}
	if got := unbooked.text(`SELECT status || '/' || address_line1 || '/' || latitude::text FROM app.listings WHERE id = $1`, unbooked.listing); got != "draft//33.5" {
		t.Fatalf("never booked listing = %s", got)
	}
}
