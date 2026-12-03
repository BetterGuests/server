package pricing

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

func TestDiscountCents(t *testing.T) {
	cases := []struct {
		name    string
		stay    int
		percent int
		want    int
	}{
		{"ten percent of a round stay", 30000, 10, 3000},
		{"half a cent rounds up", 1010, 5, 51},
		{"under half a cent rounds down", 1009, 5, 50},
		{"zero percent", 30000, 0, 0},
		{"negative percent", 30000, -5, 0},
		{"percent above the maximum is capped", 10000, 90, 2000},
		{"zero stay", 0, 10, 0},
		{"negative stay", -100, 10, 0},
		{"one cent stay never goes below zero", 1, 20, 0},
		{"very large stay", 1_000_000_000, 15, 150_000_000},
	}
	for _, testCase := range cases {
		got := DiscountCents(testCase.stay, testCase.percent)
		if got != testCase.want || got < 0 || got > max(testCase.stay, 0) {
			t.Errorf("%s: got %d, want %d", testCase.name, got, testCase.want)
		}
	}
}

type quoteStoreStub struct {
	Store
	quote Quote
	err   error
}

func (stub quoteStoreStub) Quote(context.Context, uuid.UUID, Dates) (Quote, error) {
	return stub.quote, stub.err
}

type discountsStub struct {
	tier    string
	percent int
	err     error
}

func (stub discountsStub) GuestDiscount(context.Context, uuid.UUID, uuid.UUID) (string, int, error) {
	return stub.tier, stub.percent, stub.err
}

func baseQuote() Quote {
	return Quote{
		Nights:           []Night{{Date: "2026-06-01", PriceCents: 10000}, {Date: "2026-06-02", PriceCents: 20000}},
		StayCents:        30000,
		CleaningFeeCents: 5000,
		TotalCents:       35000,
		MinimumNights:    1,
		Currency:         "usd",
	}
}

func stayDates() Dates { return Dates{From: date(1), To: date(3)} }

func TestAnonymousQuoteHasNoDiscount(t *testing.T) {
	service := NewPricingService(quoteStoreStub{quote: baseQuote()}).WithDiscounts(discountsStub{tier: "top", percent: 15})
	quote, err := service.Quote(context.Background(), uuid.New(), stayDates())
	if err != nil {
		t.Fatal(err)
	}
	if quote.GuestTier != "" || quote.DiscountPercent != 0 || quote.DiscountCents != 0 ||
		quote.StayCents != 30000 || quote.StayBeforeDiscountCents != 30000 || quote.TotalCents != 35000 {
		t.Fatalf("got %+v", quote)
	}
}

func TestGuestQuoteDiscountsTheStayButNotTheCleaningFee(t *testing.T) {
	service := NewPricingService(quoteStoreStub{quote: baseQuote()}).WithDiscounts(discountsStub{tier: "great", percent: 10})
	quote, err := service.QuoteForGuest(context.Background(), uuid.New(), uuid.New(), stayDates())
	if err != nil {
		t.Fatal(err)
	}
	if quote.GuestTier != "great" || quote.DiscountPercent != 10 || quote.DiscountCents != 3000 ||
		quote.StayBeforeDiscountCents != 30000 || quote.StayCents != 27000 ||
		quote.CleaningFeeCents != 5000 || quote.TotalCents != 32000 || len(quote.Nights) != 2 {
		t.Fatalf("got %+v", quote)
	}
}

func TestGuestQuoteForANewGuestReportsTheTierWithNoDiscount(t *testing.T) {
	service := NewPricingService(quoteStoreStub{quote: baseQuote()}).WithDiscounts(discountsStub{tier: "new"})
	quote, _ := service.QuoteForGuest(context.Background(), uuid.New(), uuid.New(), stayDates())
	if quote.GuestTier != "new" || quote.DiscountCents != 0 || quote.TotalCents != 35000 {
		t.Fatalf("got %+v", quote)
	}
}

func TestGuestQuoteWithoutDiscountsConfiguredIsUndiscounted(t *testing.T) {
	service := NewPricingService(quoteStoreStub{quote: baseQuote()})
	quote, _ := service.QuoteForGuest(context.Background(), uuid.New(), uuid.New(), stayDates())
	if quote.DiscountCents != 0 || quote.TotalCents != 35000 {
		t.Fatalf("got %+v", quote)
	}
}

func TestGuestQuoteFailsWhenTheDiscountCannotBeWorkedOut(t *testing.T) {
	service := NewPricingService(quoteStoreStub{quote: baseQuote()}).WithDiscounts(discountsStub{err: errors.New("down")})
	if _, err := service.QuoteForGuest(context.Background(), uuid.New(), uuid.New(), stayDates()); err == nil {
		t.Fatal("expected an error")
	}
}

type managerStub struct {
	Manager
	anonymous int
	guest     uuid.UUID
}

func (stub *managerStub) Quote(context.Context, uuid.UUID, Dates) (Quote, error) {
	stub.anonymous++
	return Quote{}, nil
}

func (stub *managerStub) QuoteForGuest(_ context.Context, guestID, _ uuid.UUID, _ Dates) (Quote, error) {
	stub.guest = guestID
	return Quote{GuestTier: "good", DiscountPercent: 5}, nil
}

func quoteRequest(guestID uuid.UUID) *http.Request {
	req := httptest.NewRequest(http.MethodGet, "/api/v1/listings/"+uuid.NewString()+"/quote?starts_on=2026-06-01&ends_on=2026-06-03", nil)
	req.SetPathValue("listing_id", uuid.NewString())
	if guestID != uuid.Nil {
		req = req.WithContext(accounts.WithUserID(req.Context(), guestID))
	}
	return req
}

func TestQuoteRouteUsesTheSignedInGuestWhenThereIsOne(t *testing.T) {
	guest := uuid.New()
	stub := &managerStub{}
	recorder := httptest.NewRecorder()
	NewHTTPHandler(stub).Quote(recorder, quoteRequest(guest))
	var body map[string]any
	if err := json.Unmarshal(recorder.Body.Bytes(), &body); err != nil {
		t.Fatal(err)
	}
	if stub.guest != guest || stub.anonymous != 0 || body["guest_tier"] != "good" || body["discount_percent"] != float64(5) {
		t.Fatalf("guest %s anonymous %d body %v", stub.guest, stub.anonymous, body)
	}
}

func TestQuoteRouteWithoutSignInIsAnonymous(t *testing.T) {
	stub := &managerStub{}
	recorder := httptest.NewRecorder()
	NewHTTPHandler(stub).Quote(recorder, quoteRequest(uuid.Nil))
	var body map[string]any
	_ = json.Unmarshal(recorder.Body.Bytes(), &body)
	for _, field := range []string{"stay_before_discount_cents", "guest_tier", "discount_percent", "discount_cents", "stay_cents", "total_cents"} {
		if _, present := body[field]; !present {
			t.Errorf("missing %s", field)
		}
	}
	if stub.anonymous != 1 || stub.guest != uuid.Nil || body["guest_tier"] != "" || body["discount_percent"] != float64(0) {
		t.Fatalf("anonymous %d guest %s body %v", stub.anonymous, stub.guest, body)
	}
}
