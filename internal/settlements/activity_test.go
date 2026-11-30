package settlements

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
	"github.com/stripe/stripe-go/v82"
)

type fakeMoney struct {
	money HostMoney
	err   error
	asked []string
	since time.Time
}

func (money *fakeMoney) Money(_ context.Context, accountID string, since time.Time) (HostMoney, error) {
	money.asked = append(money.asked, accountID)
	money.since = since
	return money.money, money.err
}

type fakeStays struct {
	stays  []UnsentStay
	asked  []uuid.UUID
	host   *HostStay
	earned []HostStay
	from   time.Time
}

func (stays *fakeStays) EarnedStays(_ context.Context, _ uuid.UUID, from, _ time.Time) ([]HostStay, error) {
	stays.from = from
	return stays.earned, nil
}

func (stays *fakeStays) HostStay(context.Context, uuid.UUID, uuid.UUID) (HostStay, bool, error) {
	if stays.host == nil {
		return HostStay{}, false, nil
	}
	return *stays.host, true, nil
}

func (stays *fakeStays) UnsentStays(_ context.Context, hostID uuid.UUID, _, _ time.Time) ([]UnsentStay, error) {
	stays.asked = append(stays.asked, hostID)
	return stays.stays, nil
}

func unsent(title string, endsOn time.Time) UnsentStay {
	return UnsentStay{
		Due:          Due{BookingID: uuid.New(), AmountCents: 10000, Currency: "usd"},
		ListingTitle: title,
		EndsOn:       endsOn,
	}
}

func day(month time.Month, number int) time.Time {
	return time.Date(2026, month, number, 0, 0, 0, 0, time.UTC)
}

func activityService(accountID string, money MoneyReader) *PayoutService {
	config := Config{Enabled: true, StartsOn: day(time.January, 1)}
	service := NewPayoutService(&memoryAccounts{saved: accountID}, &fakeOnboarder{}, fakeEmails{}, config).WithMoney(money).WithStays(&fakeStays{})
	service.now = func() time.Time { return time.Date(2026, time.November, 28, 23, 0, 0, 0, time.UTC) }
	return service
}

func TestAHostWithoutAnAccountSeesTwelveEmptyMonthsAndStripeIsNotAsked(t *testing.T) {
	money := &fakeMoney{}
	activity, err := activityService("", money).Activity(context.Background(), uuid.New())
	if err != nil || activity.HasAccount || len(money.asked) != 0 {
		t.Fatalf("activity = %+v, err = %v, asked = %v", activity, err, money.asked)
	}
	if len(activity.Months) != 12 || activity.Months[0].Month != "2025-12" || activity.Months[11].Month != "2026-11" {
		t.Fatalf("months = %+v", activity.Months)
	}
	encoded, err := json.Marshal(activity)
	if err != nil || !strings.Contains(string(encoded), `"recent":[]`) || !strings.Contains(string(encoded), `"stays":[]`) || !strings.Contains(string(encoded), `"weekly_days":[]`) {
		t.Fatalf("encoded = %s, err = %v", encoded, err)
	}
}

func TestOnlyPaidPayoutsCountAsSentAndUnarrivedOnesAreOnTheWay(t *testing.T) {
	money := &fakeMoney{money: HostMoney{
		AvailableCents: 500,
		ClearingCents:  700,
		Payouts: []BankPayout{
			{ID: "po_old", AmountCents: 1000, ArrivesOn: "2025-12-02", Status: PayoutPaid},
			{ID: "po_same_month_a", AmountCents: 200, ArrivesOn: "2026-11-03", Status: PayoutPaid},
			{ID: "po_same_month_b", AmountCents: 300, ArrivesOn: "2026-11-20", Status: PayoutPaid},
			{ID: "po_pending", AmountCents: 40, ArrivesOn: "2026-12-01", Status: PayoutPending},
			{ID: "po_transit", AmountCents: 60, ArrivesOn: "2026-11-30", Status: PayoutInTransit},
			{ID: "po_failed", AmountCents: 9000, ArrivesOn: "2026-10-05", Status: PayoutFailed},
			{ID: "po_canceled", AmountCents: 8000, ArrivesOn: "2026-10-06", Status: PayoutCanceled},
		},
	}}
	activity, err := activityService("acct_host", money).Activity(context.Background(), uuid.New())
	if err != nil {
		t.Fatal(err)
	}
	if activity.SentCents != 1500 || activity.OnTheWayCents != 100 || activity.AvailableCents != 500 || activity.ClearingCents != 700 {
		t.Fatalf("totals = %+v", activity)
	}
	if activity.Months[0].SentCents != 1000 || activity.Months[10].SentCents != 0 || activity.Months[11].SentCents != 500 {
		t.Fatalf("months = %+v", activity.Months)
	}
	if activity.Recent[0].ID != "po_pending" || activity.Recent[len(activity.Recent)-1].ID != "po_old" {
		t.Fatalf("recent = %+v", activity.Recent)
	}
	if money.asked[0] != "acct_host" || !money.since.Equal(time.Date(2025, time.December, 1, 0, 0, 0, 0, time.UTC)) {
		t.Fatalf("asked = %v since %v", money.asked, money.since)
	}
}

func TestOnlyTheNewestPayoutsAreListedWhileEveryOneIsTotalled(t *testing.T) {
	var payouts []BankPayout
	for range maxRecentShown + 3 {
		payouts = append(payouts, BankPayout{AmountCents: 100, ArrivesOn: "2026-11-02", Status: PayoutPaid})
	}
	activity, err := activityService("acct_host", &fakeMoney{money: HostMoney{Payouts: payouts}}).Activity(context.Background(), uuid.New())
	if err != nil || len(activity.Recent) != maxRecentShown || activity.SentCents != 100*(maxRecentShown+3) {
		t.Fatalf("recent = %d, sent = %d, err = %v", len(activity.Recent), activity.SentCents, err)
	}
}

func TestStaysNotYetSentAreEstimatedWithTheSettlementRulesAndHeldOnesStayOutOfTheTotal(t *testing.T) {
	reviewing := unsent("In review", day(time.November, 27))
	closed := unsent("Review closed", day(time.November, 10))
	held := unsent("Held", day(time.November, 11))
	held.Held = true
	saved := unsent("Already planned", day(time.November, 12))
	saved.Due.Saved = &Settlement{PayoutCents: 1234}
	refunded := unsent("Fully refunded", day(time.November, 13))
	refunded.Due.AdjustmentCents = 10000
	euros := unsent("Euros", day(time.November, 14))
	euros.Due.Currency = "eur"
	checksOutLater := unsent("Checks out later", day(time.November, 29))

	stays := &fakeStays{stays: []UnsentStay{closed, held, saved, refunded, euros, reviewing, checksOutLater}}
	host := uuid.New()
	activity, err := activityService("", &fakeMoney{}).WithStays(stays).Activity(context.Background(), host)
	if err != nil {
		t.Fatal(err)
	}
	full := 10000 - fees.HostShare(10000)
	want := []struct {
		title string
		cents int
		state StayState
	}{
		{"Review closed", full, StaySending},
		{"Held", full, StayOnHold},
		{"Already planned", 1234, StaySending},
		{"In review", full, StayInReview},
	}
	if len(activity.Stays) != len(want) {
		t.Fatalf("stays = %+v", activity.Stays)
	}
	for index, expected := range want {
		got := activity.Stays[index]
		if got.ListingTitle != expected.title || got.PayoutCents != expected.cents || got.State != expected.state {
			t.Errorf("stay %d = %+v, want %+v", index, got, expected)
		}
	}
	if activity.StaysCents != full*2+1234 || activity.HasAccount || stays.asked[0] != host {
		t.Fatalf("total = %d, activity = %+v", activity.StaysCents, activity)
	}
	if activity.Stays[3].EndsOn != "2026-11-27" || activity.Stays[3].ReviewEndsOn != "2026-11-30" {
		t.Fatalf("dates = %+v", activity.Stays[3])
	}
}

func TestNoStayIsPromisedWhileSettlementIsOff(t *testing.T) {
	stays := &fakeStays{stays: []UnsentStay{unsent("In review", day(time.November, 27))}}
	service := activityService("", &fakeMoney{}).WithStays(stays)
	service.config.Enabled = false
	activity, err := service.Activity(context.Background(), uuid.New())
	if err != nil || len(activity.Stays) != 0 || activity.StaysCents != 0 || len(stays.asked) != 0 {
		t.Fatalf("activity = %+v, err = %v", activity, err)
	}
}

func TestAStripeFailureIsReportedWithoutLeakingItsDetail(t *testing.T) {
	service := activityService("acct_host", &fakeMoney{err: errors.New("sk_test_secret detail")})
	handler := NewHTTPHandler(service, service).WithActivity(service)
	request := httptest.NewRequest(http.MethodGet, "/api/v1/hosting/payouts/activity", nil)
	request = request.WithContext(accounts.WithUserID(request.Context(), uuid.New()))
	response := httptest.NewRecorder()
	handler.GetActivity(response, request)
	if response.Code != http.StatusInternalServerError || strings.Contains(response.Body.String(), "sk_test") {
		t.Fatalf("status = %d, body = %s", response.Code, response.Body)
	}
}

func TestPayoutActivityNeedsASignedInHost(t *testing.T) {
	money := &fakeMoney{}
	service := activityService("acct_host", money)
	handler := NewHTTPHandler(service, service).WithActivity(service)
	response := httptest.NewRecorder()
	handler.GetActivity(response, httptest.NewRequest(http.MethodGet, "/api/v1/hosting/payouts/activity?account=acct_other", nil))
	if response.Code != http.StatusUnauthorized || len(money.asked) != 0 {
		t.Fatalf("status = %d, asked = %v", response.Code, money.asked)
	}
}

func TestStripeIsReadAsTheConnectedAccountAndOnlyDollarsCount(t *testing.T) {
	arrival := time.Date(2026, time.November, 3, 0, 0, 0, 0, time.UTC).Unix()
	seen := map[string]string{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.Method != http.MethodGet {
			t.Errorf("money must only be read, got %s %s", r.Method, r.URL.Path)
		}
		seen[r.URL.Path] = r.Header.Get("Stripe-Account")
		var body any
		switch r.URL.Path {
		case "/v1/balance":
			body = map[string]any{
				"available": []map[string]any{{"amount": 1200, "currency": "usd"}, {"amount": 99, "currency": "eur"}},
				"pending":   []map[string]any{{"amount": 3400, "currency": "usd"}},
			}
		case "/v1/accounts/acct_host":
			body = map[string]any{
				"id":       "acct_host",
				"settings": map[string]any{"payouts": map[string]any{"schedule": map[string]any{"interval": "weekly", "weekly_anchor": "friday"}}},
				"external_accounts": map[string]any{"object": "list", "data": []map[string]any{
					{"object": "bank_account", "id": "ba_1", "bank_name": "STRIPE TEST BANK", "last4": "6789", "currency": "usd", "default_for_currency": true},
				}},
			}
		case "/v1/payouts":
			body = map[string]any{"object": "list", "has_more": false, "data": []map[string]any{
				{"id": "po_usd", "object": "payout", "amount": 500, "currency": "usd", "arrival_date": arrival, "status": "paid"},
				{"id": "po_eur", "object": "payout", "amount": 800, "currency": "eur", "arrival_date": arrival, "status": "paid"},
			}}
		}
		_ = json.NewEncoder(w).Encode(body)
	}))
	defer server.Close()
	original := stripe.GetBackend(stripe.APIBackend)
	stripe.SetBackend(stripe.APIBackend, stripe.GetBackendWithConfig(stripe.APIBackend, &stripe.BackendConfig{URL: stripe.String(server.URL)}))
	defer stripe.SetBackend(stripe.APIBackend, original)

	money, err := NewStripeGateway("sk_test_unit").Money(context.Background(), "acct_host", time.Unix(arrival, 0))
	if err != nil {
		t.Fatal(err)
	}
	if money.AvailableCents != 1200 || money.ClearingCents != 3400 {
		t.Fatalf("balance = %+v", money)
	}
	if len(money.Payouts) != 1 || money.Payouts[0] != (BankPayout{ID: "po_usd", AmountCents: 500, ArrivesOn: "2026-11-03", Status: PayoutPaid}) {
		t.Fatalf("payouts = %+v", money.Payouts)
	}
	if money.Schedule.Interval != "weekly" || len(money.Schedule.WeeklyDays) != 1 || money.Schedule.WeeklyDays[0] != "friday" {
		t.Fatalf("schedule = %+v", money.Schedule)
	}
	if money.Bank == nil || *money.Bank != (Bank{Name: "STRIPE TEST BANK", Last4: "6789"}) {
		t.Fatalf("bank = %+v", money.Bank)
	}
	for _, path := range []string{"/v1/balance", "/v1/payouts"} {
		if seen[path] != "acct_host" {
			t.Fatalf("%s was read as %q", path, seen[path])
		}
	}
}
