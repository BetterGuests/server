package trust_test

import (
	"context"
	"errors"
	"fmt"
	"os"
	"slices"
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/bans"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofs"
	"github.com/BetterGuests/BetterGuests-Server/internal/trust"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

// phoneBook stands in for Clerk: the verified number of each account.
type phoneBook struct {
	mu      sync.Mutex
	numbers map[uuid.UUID]string
}

func (book *phoneBook) set(account uuid.UUID, number string) {
	book.mu.Lock()
	defer book.mu.Unlock()
	book.numbers[account] = number
}

func (book *phoneBook) VerifiedPhone(_ context.Context, account uuid.UUID) (string, error) {
	book.mu.Lock()
	defer book.mu.Unlock()
	return book.numbers[account], nil
}

// idChecks stands in for the in-house ID check.
type idChecks struct {
	mu       sync.Mutex
	verified map[uuid.UUID]uuid.UUID
}

func (checks *idChecks) pass(t *testing.T, w *world, account uuid.UUID) uuid.UUID {
	t.Helper()
	id := uuid.New()
	w.sql(`INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status, review_state, created_at, updated_at)
	       VALUES ($1, $2, $3, 'completed', 'cleared', now(), now())`, id, account, "native_test_"+id.String()[:8])
	checks.mu.Lock()
	defer checks.mu.Unlock()
	checks.verified[account] = id
	return id
}

func (checks *idChecks) CurrentVerificationID(_ context.Context, account uuid.UUID) (uuid.UUID, bool, error) {
	checks.mu.Lock()
	defer checks.mu.Unlock()
	id, ok := checks.verified[account]
	return id, ok, nil
}

type silent struct{}

func (silent) Publish(uuid.UUID, string, any) {}
func (silent) Disconnect(uuid.UUID)           {}

type world struct {
	t         *testing.T
	ctx       context.Context
	pool      *pgxpool.Pool
	superuser *pgx.Conn
	phones    *phoneBook
	checks    *idChecks
	service   *trust.Service
	bookings  *bookings.BookingService
	bans      *bans.BanService
	admin     uuid.UUID
	host      uuid.UUID
	listing   uuid.UUID
}

func (w *world) sql(statement string, args ...any) {
	w.t.Helper()
	if _, err := w.superuser.Exec(w.ctx, statement, args...); err != nil {
		w.t.Fatal(err)
	}
}

func (w *world) account() uuid.UUID {
	w.t.Helper()
	return dbtest.SignedUpAccount(w.t, w.ctx, w.pool)
}

func newWorld(t *testing.T) *world {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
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

	w := &world{t: t, ctx: ctx, pool: pool, superuser: superuser,
		phones: &phoneBook{numbers: map[uuid.UUID]string{}}, checks: &idChecks{verified: map[uuid.UUID]uuid.UUID{}}}
	w.admin, w.host = w.account(), w.account()
	w.sql(`INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, w.admin, w.admin.String()+"@example.test")
	t.Cleanup(func() {
		_, _ = superuser.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, w.admin)
	})
	hasher, err := trust.NewHasher("000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f")
	if err != nil {
		t.Fatal(err)
	}
	w.service = trust.NewService(trust.NewPostgresStore(pool), w.phones, w.checks, hasher)
	w.bookings = bookings.NewBookingService(bookings.NewPostgresBookingStore(pool)).WithGate(w.service)
	w.bans = bans.NewBanService(bans.NewPostgresBanStore(pool), proofs.NewProofService(proofs.NewPostgresProofStore(pool), nil), silent{})
	listing, err := listings.NewListingService(listings.NewPostgresListingStore(pool)).CreateListing(ctx, w.host, listings.CreateListingInput{
		Title: "Trust House", Description: "A complete listing used by the trust integration test.",
		Address: listings.Address{Line1: "1 Trust Way " + dbtest.UniqueStreetCode(), City: "Carbondale", CountryCode: "US", Latitude: 37.7, Longitude: -89.2},
		Type:    listings.EntirePlace, PropertyType: listings.House, MaxGuests: 4,
		MinimumAgeToBook: 21, Bedrooms: 2, Beds: 2, Bathrooms: 1.5,
		Amenities: []listings.Amenity{listings.WiFi},
	})
	if err != nil {
		t.Fatal(err)
	}
	w.listing = listing.ID
	w.sql(`UPDATE app.listings SET status = 'published', nightly_price_cents = 20000, cleaning_fee_cents = 0, time_zone = 'America/Chicago' WHERE id = $1`, listing.ID)
	return w
}

// basics gives an account a verified phone and the current agreement.
func (w *world) basics(account uuid.UUID, phone string) {
	w.t.Helper()
	w.phones.set(account, phone)
	if _, err := w.service.SyncPhone(w.ctx, account); err != nil {
		w.t.Fatal(err)
	}
	if _, err := w.service.AcceptAgreement(w.ctx, account, trust.AgreementVersion); err != nil {
		w.t.Fatal(err)
	}
}

func (w *world) book(guest uuid.UUID, daysOut, nights int) (bookings.Booking, error) {
	start := time.Now().In(chicago()).AddDate(0, 0, daysOut)
	start = time.Date(start.Year(), start.Month(), start.Day(), 0, 0, 0, 0, time.UTC)
	return w.bookings.CreateBooking(w.ctx, guest, bookings.CreateBookingInput{ListingID: w.listing, StartsOn: start, EndsOn: start.AddDate(0, 0, nights)})
}

func chicago() *time.Location {
	location, _ := time.LoadLocation("America/Chicago")
	return location
}

var phoneCounter atomic.Int64

// uniquePhone returns a fresh valid number, so runs don't collide.
func uniquePhone() string {
	return fmt.Sprintf("+1556%07d", (time.Now().UnixNano()/1000+phoneCounter.Add(1))%10_000_000)
}

func missing(err error) []string {
	var steps *bookings.StepsRequiredError
	if errors.As(err, &steps) {
		return steps.Missing
	}
	return nil
}

func TestProgressiveVerificationAgainstPostgres(t *testing.T) {
	w := newWorld(t)

	t.Run("a new guest must add a phone and accept the agreement first", func(t *testing.T) {
		guest := w.account()
		_, err := w.book(guest, 10, 2)
		if !slices.Equal(missing(err), []string{"phone", "agreement"}) {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("the phone comes from Clerk, never from the request, and only its hash is kept", func(t *testing.T) {
		guest := w.account()
		if _, err := w.service.SyncPhone(w.ctx, guest); !errors.Is(err, trust.ErrNoVerifiedPhone) {
			t.Fatalf("no verified number: err = %v", err)
		}
		number := uniquePhone()
		w.phones.set(guest, number)
		status, err := w.service.SyncPhone(w.ctx, guest)
		if err != nil || !status.PhoneVerified {
			t.Fatalf("status = %+v, %v", status, err)
		}
		var stored []byte
		if err := w.superuser.QueryRow(w.ctx, `SELECT value_hash FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'`, guest).Scan(&stored); err != nil {
			t.Fatal(err)
		}
		if len(stored) != 32 || string(stored) == number {
			t.Fatal("the number itself was stored")
		}
		// Removing the number in Clerk removes it here too.
		w.phones.set(guest, "")
		if _, err := w.service.SyncPhone(w.ctx, guest); !errors.Is(err, trust.ErrNoVerifiedPhone) {
			t.Fatalf("err = %v", err)
		}
		if status, _ := w.service.Status(w.ctx, guest); status.PhoneVerified {
			t.Fatal("a removed number still counts")
		}
	})

	t.Run("only the agreement version the website shows can be accepted", func(t *testing.T) {
		guest := w.account()
		if _, err := w.service.AcceptAgreement(w.ctx, guest, "guest-agreement-old"); !errors.Is(err, trust.ErrAgreementOutdated) {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("a returning-guest-style booking with no trigger needs only the basics", func(t *testing.T) {
		guest := w.account()
		w.basics(guest, uniquePhone())
		booking, err := w.book(guest, 10, 2)
		if err != nil || booking.VerificationLevel != "basic" || booking.VerificationID != nil {
			t.Fatalf("booking = %+v, %v", booking, err)
		}
		var level string
		if err := w.superuser.QueryRow(w.ctx, `SELECT verification_level FROM app.bookings WHERE id = $1`, booking.ID).Scan(&level); err != nil || level != "basic" {
			t.Fatalf("stored level %q, %v", level, err)
		}
	})

	t.Run("each trigger asks for the ID check, and a passed check lets the booking through", func(t *testing.T) {
		for _, tc := range []struct {
			name           string
			daysOut, night int
		}{
			{"first stay arriving tomorrow", 1, 2},
			{"total $1,500 or more", 20, 8}, // 8 x $200 = $1,600
			{"14 nights or more", 30, 14},
		} {
			guest := w.account()
			w.basics(guest, uniquePhone())
			if _, err := w.book(guest, tc.daysOut, tc.night); !slices.Equal(missing(err), []string{"id_check"}) {
				t.Fatalf("%s: err = %v", tc.name, err)
			}
			verification := w.checks.pass(t, w, guest)
			booking, err := w.book(guest, tc.daysOut, tc.night)
			if err != nil || booking.VerificationLevel != "id_check" || booking.VerificationID == nil || *booking.VerificationID != verification {
				t.Fatalf("%s: booking = %+v, %v", tc.name, booking, err)
			}
		}
	})

	t.Run("only the host can require ID for a listing, and then every guest needs it", func(t *testing.T) {
		stranger := w.account()
		if err := w.service.SetListingRequirement(w.ctx, stranger, w.listing, true); !errors.Is(err, trust.ErrNotListingHost) {
			t.Fatalf("stranger err = %v", err)
		}
		if err := w.service.SetListingRequirement(w.ctx, w.host, w.listing, true); err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = w.service.SetListingRequirement(context.Background(), w.host, w.listing, false) })
		guest := w.account()
		w.basics(guest, uniquePhone())
		decision, err := w.service.Requirements(w.ctx, guest, w.listing, time.Now().AddDate(0, 0, 10), time.Now().AddDate(0, 0, 12))
		if err != nil || !slices.Contains(decision.Triggers, trust.TriggerHostRequires) {
			t.Fatalf("decision = %+v, %v", decision, err)
		}
		if err := w.service.SetListingRequirement(w.ctx, w.host, w.listing, false); err != nil {
			t.Fatal(err)
		}
	})

	t.Run("only an admin can flag an account, never their own", func(t *testing.T) {
		guest := w.account()
		w.basics(guest, uniquePhone())
		if err := w.service.SetTeamRequirement(w.ctx, w.host, guest, true, "Damage report"); !errors.Is(err, trust.ErrNotAdmin) {
			t.Fatalf("non-admin err = %v", err)
		}
		if err := w.service.SetTeamRequirement(w.ctx, w.admin, w.admin, true, "Self"); !errors.Is(err, trust.ErrNotAdmin) {
			t.Fatalf("self-flag err = %v", err)
		}
		if err := w.service.SetTeamRequirement(w.ctx, w.admin, guest, true, ""); !errors.Is(err, trust.ErrReasonRequired) {
			t.Fatalf("no reason err = %v", err)
		}
		if err := w.service.SetTeamRequirement(w.ctx, w.admin, guest, true, "Damage report"); err != nil {
			t.Fatal(err)
		}
		if _, err := w.book(guest, 10, 2); !slices.Equal(missing(err), []string{"id_check"}) {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("a phone on two accounts asks both for the ID check", func(t *testing.T) {
		first, second := w.account(), w.account()
		shared := uniquePhone()
		w.basics(first, shared)
		w.basics(second, shared)
		for _, guest := range []uuid.UUID{first, second} {
			if _, err := w.book(guest, 10, 2); !slices.Equal(missing(err), []string{"id_check"}) {
				t.Fatalf("err = %v", err)
			}
		}
	})

	t.Run("a banned guest's phone or card on a new account is refused, even with an ID check", func(t *testing.T) {
		banned, phoneTwin, cardTwin := w.account(), w.account(), w.account()
		bannedPhone, bannedCard := uniquePhone(), "fp_"+uuid.NewString()
		w.basics(banned, bannedPhone)
		w.service.RecordCard(w.ctx, banned, bannedCard)
		if _, err := w.bans.Ban(w.ctx, w.admin, bans.Request{AccountID: banned, Reason: "Party and damage."}); err != nil {
			t.Fatal(err)
		}
		w.basics(phoneTwin, bannedPhone)
		w.checks.pass(t, w, phoneTwin)
		if _, err := w.book(phoneTwin, 10, 2); !errors.Is(err, bookings.ErrBookingRefused) {
			t.Fatalf("same phone: err = %v", err)
		}
		w.basics(cardTwin, uniquePhone())
		w.service.RecordCard(w.ctx, cardTwin, bannedCard)
		if linked, err := w.service.LinkedToBan(w.ctx, cardTwin); err != nil || !linked {
			t.Fatalf("same card: linked = %v, %v", linked, err)
		}
		if _, err := w.book(cardTwin, 10, 2); !errors.Is(err, bookings.ErrBookingRefused) {
			t.Fatalf("same card: err = %v", err)
		}
	})

	t.Run("one account can't see another's identifiers or ask about them", func(t *testing.T) {
		owner, snoop := w.account(), w.account()
		w.basics(owner, uniquePhone())
		var visible, overlapRows int
		err := db.WithUserTx(w.ctx, w.pool, snoop.String(), func(tx pgx.Tx) error {
			if err := tx.QueryRow(w.ctx, `SELECT count(*) FROM app.account_identifiers WHERE account_id = $1`, owner).Scan(&visible); err != nil {
				return err
			}
			return tx.QueryRow(w.ctx, `SELECT count(*) FROM app.identifier_overlap($1)`, owner).Scan(&overlapRows)
		})
		if err != nil || visible != 0 || overlapRows != 0 {
			t.Fatalf("snoop saw %d identifiers, %d overlap rows, %v", visible, overlapRows, err)
		}
		err = db.WithUserTx(w.ctx, w.pool, snoop.String(), func(tx pgx.Tx) error {
			_, err := tx.Exec(w.ctx, `INSERT INTO app.account_identifiers (account_id, kind, value_hash) VALUES ($1, 'phone', $2)`, owner, make([]byte, 32))
			return err
		})
		if err == nil {
			t.Fatal("wrote an identifier for another account")
		}
	})

	t.Run("the database refuses a progressive booking without the basics or the ID check", func(t *testing.T) {
		guest := w.account()
		insert := func(level string, verification *uuid.UUID) error {
			return db.WithUserTx(w.ctx, w.pool, guest.String(), func(tx pgx.Tx) error {
				start := time.Now().AddDate(0, 0, 40)
				_, err := tx.Exec(w.ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, verification_id, verification_level)
					VALUES ($1, $2, $3, 'requested', $4, $5, now(), $6, $7)`, uuid.New(), w.listing, guest, start, start.AddDate(0, 0, 2), verification, level)
				return err
			})
		}
		if err := insert("basic", nil); err == nil {
			t.Fatal("booked without a phone or agreement")
		}
		w.basics(guest, uniquePhone())
		if err := insert("id_check", nil); err == nil {
			t.Fatal("an ID-check booking without a verification was accepted")
		}
	})
}

func TestDeletingAnAccountForgetsItsHashesUnlessItIsBanned(t *testing.T) {
	w := newWorld(t)
	deletion := accountdeletion.NewPostgresAccountDeletionStore(w.pool)
	plain, banned := w.account(), w.account()
	w.basics(plain, uniquePhone())
	w.basics(banned, uniquePhone())
	w.service.RecordCard(w.ctx, plain, "fp_"+uuid.NewString())
	if _, err := w.bans.Ban(w.ctx, w.admin, bans.Request{AccountID: banned, Reason: "Damage."}); err != nil {
		t.Fatal(err)
	}
	for _, account := range []uuid.UUID{plain, banned} {
		if err := deletion.DeleteData(w.ctx, account, nil); err != nil {
			t.Fatalf("delete %s: %v", account, err)
		}
	}
	count := func(account uuid.UUID) int {
		var n int
		if err := w.superuser.QueryRow(w.ctx, `SELECT count(*) FROM app.account_identifiers WHERE account_id = $1`, account).Scan(&n); err != nil {
			t.Fatal(err)
		}
		return n
	}
	if n := count(plain); n != 0 {
		t.Fatalf("a deleted account kept %d hashes", n)
	}
	if n := count(banned); n == 0 {
		t.Fatal("a banned account's hashes were deleted, so it could come back")
	}
}

func TestReviewFixes(t *testing.T) {
	w := newWorld(t)

	t.Run("a number Clerk reports but we can't use forgets the old one", func(t *testing.T) {
		guest := w.account()
		w.basics(guest, uniquePhone())
		w.phones.set(guest, "not-a-number")
		if _, err := w.service.SyncPhone(w.ctx, guest); !errors.Is(err, trust.ErrNoVerifiedPhone) {
			t.Fatalf("err = %v", err)
		}
		if status, _ := w.service.Status(w.ctx, guest); status.PhoneVerified {
			t.Fatal("the old number still counts")
		}
	})

	t.Run("re-flagging keeps the newest reason", func(t *testing.T) {
		guest := w.account()
		if err := w.service.SetTeamRequirement(w.ctx, w.admin, guest, true, "Noise complaint"); err != nil {
			t.Fatal(err)
		}
		if err := w.service.SetTeamRequirement(w.ctx, w.admin, guest, true, "Damage claim 123"); err != nil {
			t.Fatal(err)
		}
		var reason string
		if err := w.superuser.QueryRow(w.ctx, `SELECT reason FROM app.account_id_requirements WHERE account_id = $1`, guest).Scan(&reason); err != nil || reason != "Damage claim 123" {
			t.Fatalf("reason = %q, %v", reason, err)
		}
	})

	t.Run("an ID check that vanished asks for the check instead of failing", func(t *testing.T) {
		guest := w.account()
		w.basics(guest, uniquePhone())
		// Verified per the stand-in, but no such row: the database lock
		// would refuse the insert, so the gate must not let it through.
		w.checks.mu.Lock()
		w.checks.verified[guest] = uuid.New()
		w.checks.mu.Unlock()
		// Tomorrow in the listing's time zone: a UTC date is a day further
		// out every evening in Chicago, which fell outside the trigger.
		tomorrow := time.Now().In(chicago()).AddDate(0, 0, 1)
		decision, err := w.service.Requirements(w.ctx, guest, w.listing, tomorrow, tomorrow.AddDate(0, 0, 2))
		if err != nil || decision.Level != trust.LevelIDCheck {
			t.Fatalf("decision = %+v, %v", decision, err)
		}
		if _, err := w.book(guest, 1, 2); err == nil {
			t.Fatal("booked with an ID check that doesn't belong to the guest")
		}
	})

	t.Run("the database refuses an ID-check booking on a revoked, rejected or old check", func(t *testing.T) {
		for name, spoil := range map[string]string{
			"revoked":  `UPDATE app.identity_verifications SET revoked_at = now() WHERE id = $1`,
			"rejected": `UPDATE app.identity_verifications SET review_state = 'rejected' WHERE id = $1`,
			"expired":  `UPDATE app.identity_verifications SET last_event_at = now() - interval '366 days' WHERE id = $1`,
			"failed":   `UPDATE app.identity_verifications SET status = 'failed' WHERE id = $1`,
		} {
			guest := w.account()
			w.basics(guest, uniquePhone())
			verification := w.checks.pass(t, w, guest)
			w.sql(spoil, verification)
			err := db.WithUserTx(w.ctx, w.pool, guest.String(), func(tx pgx.Tx) error {
				start := time.Now().AddDate(0, 0, 70)
				_, err := tx.Exec(w.ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, verification_id, verification_level)
					VALUES ($1, $2, $3, 'requested', $4, $5, now(), $6, 'id_check')`, uuid.New(), w.listing, guest, start, start.AddDate(0, 0, 2), verification)
				return err
			})
			if err == nil {
				t.Fatalf("%s: the database accepted an ID-check booking on a check that doesn't count", name)
			}
		}
	})

	t.Run("an ID-check booking can't borrow another account's verification", func(t *testing.T) {
		owner, borrower := w.account(), w.account()
		w.basics(borrower, uniquePhone())
		verification := w.checks.pass(t, w, owner)
		err := db.WithUserTx(w.ctx, w.pool, borrower.String(), func(tx pgx.Tx) error {
			start := time.Now().AddDate(0, 0, 50)
			_, err := tx.Exec(w.ctx, `INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, verification_id, verification_level)
				VALUES ($1, $2, $3, 'requested', $4, $5, now(), $6, 'id_check')`, uuid.New(), w.listing, borrower, start, start.AddDate(0, 0, 2), verification)
			return err
		})
		if err == nil {
			t.Fatal("a booking used someone else's ID check")
		}
	})
}

func TestTheTotalUsesTheNightByNightPrices(t *testing.T) {
	w := newWorld(t)
	guest := w.account()
	w.basics(guest, uniquePhone())
	start := time.Now().In(chicago()).AddDate(0, 0, 60)
	start = time.Date(start.Year(), start.Month(), start.Day(), 0, 0, 0, 0, time.UTC)
	// $200 a night normally, but one night of this stay is priced at $1,400.
	w.sql(`INSERT INTO app.listing_night_rates (listing_id, night, price_cents) VALUES ($1, $2, 140000)`, w.listing, start)
	decision, err := w.service.Requirements(w.ctx, guest, w.listing, start, start.AddDate(0, 0, 2))
	if err != nil || !slices.Contains(decision.Triggers, trust.TriggerHighTotal) {
		t.Fatalf("$1,600 stay: decision = %+v, %v", decision, err)
	}
}

func TestAPersonCanClearAnInnocentLink(t *testing.T) {
	w := newWorld(t)
	banned, spouse := w.account(), w.account()
	card := "fp_" + uuid.NewString()
	w.basics(banned, uniquePhone())
	w.service.RecordCard(w.ctx, banned, card)
	if _, err := w.bans.Ban(w.ctx, w.admin, bans.Request{AccountID: banned, Reason: "Party."}); err != nil {
		t.Fatal(err)
	}
	w.basics(spouse, uniquePhone())
	w.service.RecordCard(w.ctx, spouse, card) // the family card
	if _, err := w.book(spouse, 70, 2); !errors.Is(err, bookings.ErrBookingRefused) {
		t.Fatalf("before review: err = %v", err)
	}
	if err := w.service.SetLinkClearance(w.ctx, w.host, spouse, true, "Shared card"); !errors.Is(err, trust.ErrNotAdmin) {
		t.Fatalf("non-admin err = %v", err)
	}
	if err := w.service.SetLinkClearance(w.ctx, w.admin, spouse, true, ""); !errors.Is(err, trust.ErrReasonRequired) {
		t.Fatalf("no reason err = %v", err)
	}
	if err := w.service.SetLinkClearance(w.ctx, w.admin, spouse, true, "Spouse shares the card; reviewed by support"); err != nil {
		t.Fatal(err)
	}
	if linked, err := w.service.LinkedToBan(w.ctx, spouse); err != nil || linked {
		t.Fatalf("after review: linked = %v, %v", linked, err)
	}
	if _, err := w.book(spouse, 70, 2); err != nil {
		t.Fatalf("after review: err = %v", err)
	}
	if linked, _ := w.service.LinkedToBan(w.ctx, banned); linked {
		t.Fatal("the banned account itself changed")
	}
}
