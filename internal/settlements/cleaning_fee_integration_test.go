package settlements

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/cashback"
	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/notifications"
	"github.com/BetterGuests/BetterGuests-Server/internal/payments"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type recordingIntents struct{ asked []payments.IntentParams }

func (intents *recordingIntents) CreateIntent(_ context.Context, params payments.IntentParams) (payments.Intent, error) {
	intents.asked = append(intents.asked, params)
	return payments.Intent{ID: "pi_clean_" + uuid.NewString(), ClientSecret: "secret"}, nil
}

type ledger struct {
	captured  map[uuid.UUID]int
	returned  map[uuid.UUID]int
	refunds   map[uuid.UUID]int
	transfers map[uuid.UUID]int
	intents   map[string]uuid.UUID
}

func (gateway *ledger) Charge(_ context.Context, intentID string, bookingID uuid.UUID) (Charge, error) {
	return Charge{ID: "ch_" + intentID, CapturedCents: gateway.captured[bookingID], RefundedCents: gateway.returned[bookingID]}, nil
}

func (gateway *ledger) Refund(_ context.Context, request RefundRequest) (string, error) {
	gateway.refunds[request.BookingID] += request.AmountCents
	return "re_clean_" + request.BookingID.String(), nil
}

func (gateway *ledger) FindTransfer(context.Context, uuid.UUID) (string, bool, error) {
	return "", false, nil
}

func (gateway *ledger) Transfer(_ context.Context, request TransferRequest) (string, error) {
	gateway.transfers[request.BookingID] += request.AmountCents
	return "tr_clean_" + request.BookingID.String(), nil
}

func (gateway *ledger) TransfersActive(context.Context, string) (bool, error) { return true, nil }

type onlyBookings struct {
	*PostgresSettlementStore
	wanted map[uuid.UUID]int
}

func (store onlyBookings) ListDue(ctx context.Context, earliest, latest time.Time, _ int) ([]Due, error) {
	due, err := store.PostgresSettlementStore.ListDue(ctx, earliest, latest, 500)
	var mine []Due
	for _, booking := range due {
		if _, ok := store.wanted[booking.BookingID]; ok {
			mine = append(mine, booking)
		}
	}
	return mine, err
}

type sentRefunds struct{ ledger *ledger }

func (gateway sentRefunds) Refund(_ context.Context, refund cancellations.PendingRefund) (cancellations.RefundResult, error) {
	gateway.ledger.returned[refund.BookingID] += refund.AmountCents
	return cancellations.RefundResult{ID: "re_cancel_" + refund.BookingID.String(), Status: cancellations.RefundSucceeded}, nil
}

type noHolds struct{}

func (noHolds) Release(context.Context, uuid.UUID, uuid.UUID) error { return nil }

type quiet struct{}

func (quiet) Publish(uuid.UUID, string, any) {}

type verified struct{}

func (verified) HasCompleted(context.Context, uuid.UUID) (bool, error) { return true, nil }

func TestACleaningFeeFromRequestToSettlement(t *testing.T) {
	databaseURL, superuserURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	superuser, err := pgx.Connect(ctx, superuserURL)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = superuser.Close(context.Background()) }()

	hostID := dbtest.SignedUpAccount(t, ctx, pool)
	listingStore := listings.NewPostgresListingStore(pool)
	listingService := listings.NewListingService(listingStore).WithMedia(listingStore, nil)
	listing, err := listingService.CreateListing(ctx, hostID, listings.CreateListingInput{
		Title: "Clean Fee House", Description: "A complete listing used by the cleaning fee test.",
		Address: listings.Address{Line1: "6 Broom Way " + dbtest.UniqueStreetCode(), City: "Phoenix", CountryCode: "US", Latitude: 33.4, Longitude: -112.1},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	as := func(userID uuid.UUID, query string, arguments ...any) error {
		return db.WithUserTx(ctx, pool, userID.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(ctx, query, arguments...)
			return err
		})
	}
	must := func(err error) {
		t.Helper()
		if err != nil {
			t.Fatal(err)
		}
	}
	must(as(hostID, `UPDATE app.listings SET status = 'published', nightly_price_cents = 20000, cleaning_fee_cents = 9999 WHERE id = $1`, listing.ID))

	cashbackStore := cashback.NewPostgresCashbackStore(pool)
	cashbackService := cashback.NewCashbackService(cashbackStore, verified{}, nil)
	paymentStore := payments.NewPostgresPaymentStore(pool)
	intents := &recordingIntents{}
	paymentService := payments.NewPaymentService(paymentStore, intents, nil, payments.Config{})
	bookingStore := bookings.NewPostgresBookingStore(pool)
	settlementStore := NewPostgresSettlementStore(pool)
	_, err = settlementStore.SaveHostAccount(ctx, hostID, "acct_clean_"+uuid.NewString())
	must(err)
	money := &ledger{captured: map[uuid.UUID]int{}, returned: map[uuid.UUID]int{}, refunds: map[uuid.UUID]int{}, transfers: map[uuid.UUID]int{}}

	request := func(startsInDays int) (uuid.UUID, uuid.UUID) {
		t.Helper()
		bookingID, guestID := uuid.New(), dbtest.SignedUpAccount(t, ctx, pool)
		must(as(guestID, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, cleaning_fee_cents)
			VALUES ($1, $2, $3, 'requested', CURRENT_DATE + $4::int, CURRENT_DATE + $4::int + 2, 1)`, bookingID, listing.ID, guestID, startsInDays))
		return bookingID, guestID
	}
	pay := func(bookingID, guestID uuid.UUID, wanted int) {
		t.Helper()
		must(as(hostID, `UPDATE app.bookings SET status = 'pending', decided_at = now() - interval '1 day' WHERE id = $1`, bookingID))
		checkout, err := paymentService.StartCheckout(ctx, guestID, bookingID)
		if errors.Is(err, payments.ErrBookingNotPayable) {
			intentID := "pi_past_" + uuid.NewString()
			now := time.Now().UTC()
			must(paymentStore.CreatePayment(ctx, payments.Payment{ID: uuid.New(), BookingID: bookingID, GuestID: guestID, HostID: hostID, StripePaymentIntentID: intentID, AmountCents: wanted, Currency: "usd", Status: payments.StatusPending, CreatedAt: now, UpdatedAt: now}))
			checkout = payments.CheckoutResult{PaymentIntentID: intentID, AmountCents: wanted}
		} else {
			must(err)
		}
		if checkout.AmountCents != wanted {
			t.Fatalf("charged %d, want %d", checkout.AmountCents, wanted)
		}
		must(paymentStore.ApplyOutcome(ctx, guestID, checkout.PaymentIntentID, payments.StatusSucceeded, time.Now().UTC()))
		money.captured[bookingID] = wanted
	}
	photos := func(bookingID, guestID uuid.UUID, tasks []string) {
		t.Helper()
		for _, task := range tasks {
			must(as(guestID, `INSERT INTO app.booking_task_submissions (id, booking_id, guest_id, task_key, photo_url, status, created_at, updated_at)
				VALUES ($1, $2, $3, $4, 'cashback/photo.jpg', 'checking', now(), now())`, uuid.New(), bookingID, guestID, task))
		}
	}

	earlier, earlierGuest := request(-400)

	if _, err := listingService.SetCleaningFee(ctx, hostID, listing.ID, 499); !errors.Is(err, listings.ErrInvalidCleaningFee) {
		t.Fatalf("a fee under the minimum: %v", err)
	}
	if err := as(hostID, `UPDATE app.listings SET refundable_cleaning_fee_cents = 499 WHERE id = $1`, listing.ID); err == nil {
		t.Fatal("the database accepted a fee under the minimum")
	}
	must(cashbackStore.SaveListingPlan(ctx, hostID, listing.ID, []byte(`[{"key":"kitchen","amount_cents":0,"chores":[]}]`)))
	if _, err := listingService.SetCleaningFee(ctx, hostID, listing.ID, 6000); !errors.Is(err, listings.ErrCleaningFeeNeedsChore) {
		t.Fatalf("a fee without chores: %v", err)
	}
	must(as(hostID, `UPDATE app.listings SET chore_plan = NULL WHERE id = $1`, listing.ID))

	published, err := listingStore.GetPublished(ctx, listing.ID)
	must(err)
	if published.Price.CleaningFeeCents != 0 {
		t.Fatalf("a stale stored fee is being charged: %+v", published.Price)
	}

	if _, err := listingService.SetCleaningFee(ctx, dbtest.SignedUpAccount(t, ctx, pool), listing.ID, 6000); !errors.Is(err, listings.ErrNotListingOwner) {
		t.Fatalf("a stranger set the fee: %v", err)
	}
	setup, err := listingService.SetCleaningFee(ctx, hostID, listing.ID, 6000)
	must(err)
	published, err = listingStore.GetPublished(ctx, listing.ID)
	must(err)
	offered := 0
	for _, group := range published.CashBack {
		offered += group.AmountCents
	}
	if setup.CleaningFeeCents != 6000 || published.Price.CleaningFeeCents != 6000 || offered != 6000 {
		t.Fatalf("setup %d, price %+v, offered %d", setup.CleaningFeeCents, published.Price, offered)
	}

	allAccepted, allGuest := request(-360)
	someRejected, someGuest := request(-340)
	noPhotos, noPhotosGuest := request(-320)
	reported, reportedGuest := request(-300)
	late, lateGuest := request(2)
	early, earlyGuest := request(60)

	_, err = listingService.SetCleaningFee(ctx, hostID, listing.ID, 90000)
	must(err)
	one := chores.Plan{{Key: "lock_up", AmountCents: 100, Chores: []chores.Chore{{Key: "take_out_trash", Label: "Take out the trash"}}}}
	_, err = cashbackService.SaveListingPlan(ctx, hostID, listing.ID, one)
	must(err)
	if _, err := cashbackService.SaveListingPlan(ctx, hostID, listing.ID, chores.Plan{}); !errors.Is(err, cashback.ErrInvalidPlan) {
		t.Fatalf("removed every chore while charging a fee: %v", err)
	}
	if err := cashbackStore.SaveListingPlan(ctx, hostID, listing.ID, []byte(`[]`)); !errors.Is(err, cashback.ErrInvalidPlan) {
		t.Fatalf("the database accepted a fee without chores: %v", err)
	}

	if err := as(hostID, `UPDATE app.bookings SET cleaning_fee_cents = 0 WHERE id = $1`, allAccepted); err == nil {
		t.Fatal("the host changed the fee on a booking")
	}
	if _, err := superuser.Exec(ctx, `UPDATE app.bookings SET cleaning_fee_cents = 0 WHERE id = $1`, allAccepted); err == nil {
		t.Fatal("the fee on a booking was changed")
	}
	if err := paymentStore.CreatePayment(ctx, payments.Payment{ID: uuid.New(), BookingID: allAccepted, GuestID: allGuest, HostID: hostID, StripePaymentIntentID: "pi_short_" + uuid.NewString(), AmountCents: 40000, Currency: "usd", Status: payments.StatusPending, CreatedAt: time.Now(), UpdatedAt: time.Now()}); err == nil {
		t.Fatal("a payment without the cleaning fee was recorded")
	}

	detail, err := bookingStore.Get(ctx, allGuest, allAccepted)
	must(err)
	if detail.CleaningFeeCents != 6000 || detail.TotalCents != 46000 {
		t.Fatalf("detail = %+v", detail)
	}
	kept, err := bookingStore.Get(ctx, earlierGuest, earlier)
	must(err)
	if kept.CleaningFeeCents != 0 || kept.TotalCents != 40000 {
		t.Fatalf("an existing booking changed: %+v", kept)
	}

	pay(earlier, earlierGuest, 40000)
	pay(allAccepted, allGuest, 46000)
	pay(someRejected, someGuest, 46000)
	pay(noPhotos, noPhotosGuest, 46000)
	pay(reported, reportedGuest, 46000)
	pay(late, lateGuest, 46000)
	pay(early, earlyGuest, 46000)
	if len(intents.asked) != 2 || intents.asked[0].AmountCents != 46000 || intents.asked[1].AmountCents != 46000 {
		t.Fatalf("Stripe was asked for %+v", intents.asked)
	}

	photos(earlier, earlierGuest, everyTask)
	photos(allAccepted, allGuest, everyTask)
	photos(someRejected, someGuest, everyTask)
	photos(reported, reportedGuest, everyTask)
	must(as(hostID, `UPDATE app.booking_task_submissions SET status = 'rejected', note = 'Not done', reviewed_at = now(), updated_at = now()
		WHERE booking_id = $1 AND task_key IN ('run_dishwasher', 'empty_fridge')`, someRejected))

	cancelService := cancellations.NewCancellationService(cancellations.NewPostgresCancellationStore(pool), sentRefunds{money}, noHolds{}, quiet{})
	for bookingID, expected := range map[uuid.UUID]struct {
		guest  uuid.UUID
		refund int
	}{late: {lateGuest, 26000}, early: {earlyGuest, 46000}} {
		options, err := cancelService.Cancel(ctx, expected.guest, bookingID, expected.refund)
		if err != nil || options.CanCancel || options.CleaningFeeCents != 6000 {
			t.Fatalf("cancel: %+v %v", options, err)
		}
		if money.returned[bookingID] != expected.refund {
			t.Fatalf("returned %d, want %d", money.returned[bookingID], expected.refund)
		}
	}

	admin := dbtest.SignedUpAccount(t, ctx, pool)
	_, err = superuser.Exec(ctx, `INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, admin, admin.String()+"@example.test")
	must(err)
	reportStore := cancellations.NewPostgresCancellationStore(pool)
	reportedBooking, err := reportStore.Booking(ctx, reportedGuest, reported)
	must(err)
	must(reportStore.CreateReport(ctx, cancellations.Report{BookingID: reported, GuestID: reportedGuest, HostID: hostID, ListingTitle: "Clean Fee House", Details: "The heat was off.", AmountCents: 46000, PaymentIntentID: reportedBooking.PaymentIntentID}))
	waiting, err := reportStore.TeamReports(ctx, admin, cancellations.ReportOpen, 100)
	must(err)
	seen := false
	for _, report := range waiting {
		seen = seen || report.BookingID == reported && report.CleaningFeeCents == 6000
	}
	if !seen {
		t.Fatal("the team cannot see the cleaning fee on a report")
	}
	_, err = cancelService.Resolve(ctx, admin, reported, cancellations.Decision{RefundCents: 43000})
	must(err)

	trip, err := cashbackService.Trip(ctx, reportedGuest, reported)
	must(err)
	if trip.ExpectedCents != 3000 || trip.CapCents != 6000 {
		t.Fatalf("trip money = %+v", trip.Money)
	}
	hostTrip, err := cashbackService.HostTrip(ctx, hostID, reported)
	must(err)
	if hostTrip.ExpectedCents != 3000 || hostTrip.CleaningFeeCents != 6000 {
		t.Fatalf("host trip money = %+v", hostTrip.Money)
	}

	mail, found, err := notifications.NewPostgresNotificationStore(pool).EmailBooking(ctx, allAccepted, allGuest)
	if err != nil || !found || mail.CleaningFeeCents != 6000 || mail.AmountCents != 46000 {
		t.Fatalf("email details = %+v %v", mail, err)
	}

	wanted := map[uuid.UUID]int{earlier: 40000, allAccepted: 46000, someRejected: 46000, noPhotos: 46000, reported: 46000, late: 46000, early: 46000}
	service := NewSettlementService(onlyBookings{settlementStore, wanted}, money, Config{BatchSize: 500})
	service.now = func() time.Time { return time.Now().AddDate(1, 0, 0) }
	_, err = service.SettleDue(ctx)
	must(err)
	_, err = service.SettleDue(ctx)
	must(err)

	type split struct{ returned, platform, payout int }
	for name, test := range map[string]struct {
		booking uuid.UUID
		split   split
	}{
		"an earlier booking keeps cash back": {earlier, split{10000, 3230, 26770}},
		"all accepted":                       {allAccepted, split{6000, 3230, 36770}},
		"two rejected":                       {someRejected, split{4286, 3367, 38347}},
		"no photos":                          {noPhotos, split{0, 3710, 42290}},
		"report":                             {reported, split{3000, 0, 0}},
		"late cancellation":                  {late, split{0, 1630, 18370}},
		"full cancellation":                  {early, split{0, 0, 0}},
	} {
		platform, status := 0, ""
		err := superuser.QueryRow(ctx, `SELECT fee_cents, status FROM app.booking_settlements WHERE booking_id = $1`, test.booking).Scan(&platform, &status)
		if errors.Is(err, pgx.ErrNoRows) && test.booking == early {
			status = string(StatusSettled)
		} else if err != nil {
			t.Fatalf("%s: %v", name, err)
		}
		got := split{money.refunds[test.booking], platform, money.transfers[test.booking]}
		if got != test.split || status != string(StatusSettled) {
			t.Fatalf("%s: got %+v %s, want %+v", name, got, status, test.split)
		}
		if out := money.returned[test.booking] + got.returned + got.platform + got.payout; out != wanted[test.booking] {
			t.Fatalf("%s: money out %d, money in %d", name, out, wanted[test.booking])
		}
	}

	shown, found, err := settlementStore.HostStay(ctx, hostID, someRejected)
	if err != nil || !found || shown.Due.CleaningFeeCents != 6000 {
		t.Fatalf("host stay = %+v %v", shown, err)
	}
	payout, err := NewPayoutService(settlementStore, nil, nil, Config{Enabled: true}).WithStays(settlementStore).StayPayout(ctx, hostID, someRejected)
	if err != nil || payout == nil || payout.StayCents != 46000 || payout.CleaningFeeCents != 6000 || payout.CashbackCents != 4286 || payout.FeeCents != 3367 || payout.PayoutCents != 38347 || payout.RefundedCents != 0 {
		t.Fatalf("payout = %+v %v", payout, err)
	}
}
