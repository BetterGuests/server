package searchassist

import (
	"context"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"testing"
	"time"

	"github.com/anthropics/anthropic-sdk-go/v2/option"
)

var testNow = time.Date(2026, 11, 30, 15, 0, 0, 0, time.UTC)

func assistantAnswering(t *testing.T, stopReason, text string) (*SearchAssistService, *string) {
	t.Helper()
	sent := new(string)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		body, _ := io.ReadAll(r.Body)
		*sent = string(body)
		w.Header().Set("Content-Type", "application/json")
		_ = json.NewEncoder(w).Encode(map[string]any{
			"id": "msg_1", "type": "message", "role": "assistant", "model": string(searchModel),
			"stop_reason": stopReason, "content": []map[string]string{{"type": "text", "text": text}},
			"usage": map[string]int{"input_tokens": 1, "output_tokens": 1},
		})
	}))
	t.Cleanup(server.Close)
	service := NewSearchAssistService(Config{APIKey: "test-key"}, option.WithBaseURL(server.URL), option.WithMaxRetries(0))
	service.now = func() time.Time { return testNow }
	return service, sent
}

func interpretAnswer(t *testing.T, answer string) (Interpretation, error) {
	t.Helper()
	service, _ := assistantAnswering(t, "end_turn", answer)
	return service.Interpret(context.Background(), Query{Text: "somewhere nice", Today: "2026-11-30"})
}

func TestInterpretReturnsTheSearchSettings(t *testing.T) {
	service, sent := assistantAnswering(t, "end_turn", `{"place":" Gatlinburg, TN ","check_in":"2026-12-11","check_out":"2026-12-13","flexible_length":"","flexible_months":[],"adults":6,"children":0,"infants":0,"pets":1,"min_nightly_usd":0,"max_nightly_usd":200,"stay_type":"any","property_type":"cabin","amenities":["hot_tub","pets_allowed"],"unmatched":["quiet"]}`)
	got, err := service.Interpret(context.Background(), Query{Text: "cabin in gatlinburg with a hot tub", Today: "2026-11-30"})
	if err != nil {
		t.Fatal(err)
	}
	want := Interpretation{
		Place: "Gatlinburg, TN", CheckIn: "2026-12-11", CheckOut: "2026-12-13", FlexibleMonths: []int{},
		Adults: 6, Pets: 1, MaxNightlyUSD: 200, StayType: "any", PropertyType: "cabin",
		Amenities: []string{"hot_tub", "pets_allowed"}, Unmatched: []string{"quiet"},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("interpretation = %+v, want %+v", got, want)
	}
	for _, part := range []string{`"model":"claude-opus-5-5"`, `"effort":"low"`, "cabin in gatlinburg", "Monday", "hot_tub"} {
		if !strings.Contains(*sent, part) {
			t.Errorf("request is missing %s: %s", part, *sent)
		}
	}
}

func TestInterpretDropsSettingsTheSearchCannotUse(t *testing.T) {
	got, err := interpretAnswer(t, `{"place":"Austin","check_in":"2026-11-01","check_out":"2026-11-03","flexible_length":"fortnight","flexible_months":[3,3,13,0],"adults":900,"children":-2,"infants":0,"pets":0,"min_nightly_usd":500,"max_nightly_usd":200,"stay_type":"castle","property_type":"igloo","amenities":["moat","wifi","wifi"],"unmatched":["", "  "]}`)
	if err != nil {
		t.Fatal(err)
	}
	want := Interpretation{
		Place: "Austin", FlexibleMonths: []int{3}, Adults: maxGuests, MaxNightlyUSD: 200,
		StayType: "any", Amenities: []string{"wifi"}, Unmatched: []string{},
	}
	if !reflect.DeepEqual(got, want) {
		t.Fatalf("interpretation = %+v, want %+v", got, want)
	}
}

func TestBookableDates(t *testing.T) {
	today := time.Date(2026, 11, 30, 0, 0, 0, 0, time.UTC)
	cases := map[string]struct{ checkIn, checkOut, wantIn, wantOut string }{
		"today is allowed":             {"2026-11-30", "2026-12-02", "2026-11-30", "2026-12-02"},
		"yesterday is dropped":         {"2026-11-29", "2026-12-02", "", ""},
		"check out before check in":    {"2026-12-05", "2026-12-04", "2026-12-05", ""},
		"same day check out":           {"2026-12-05", "2026-12-05", "2026-12-05", ""},
		"too far ahead":                {"2031-01-01", "2031-01-03", "", ""},
		"longer than a year":           {"2026-12-05", "2028-01-01", "2026-12-05", ""},
		"words instead of a date":      {"next friday", "", "", ""},
		"check out without a check in": {"", "2026-12-05", "", ""},
		"a stay that crosses new year": {"2026-12-30", "2027-01-02", "2026-12-30", "2027-01-02"},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			gotIn, gotOut := bookableDates(test.checkIn, test.checkOut, today)
			if gotIn != test.wantIn || gotOut != test.wantOut {
				t.Fatalf("dates = %q, %q", gotIn, gotOut)
			}
		})
	}
}

func TestGuestDateIgnoresAClockFarFromTheServers(t *testing.T) {
	service := &SearchAssistService{now: func() time.Time { return testNow }}
	cases := map[string]string{
		"2026-11-29": "2026-11-29",
		"2026-12-01": "2026-12-01",
		"1999-01-01": "2026-11-30",
		"":           "2026-11-30",
	}
	for claimed, want := range cases {
		if got := service.guestDate(claimed).Format(time.DateOnly); got != want {
			t.Errorf("guestDate(%q) = %s, want %s", claimed, got, want)
		}
	}
}

func TestInterpretRefusesEmptyAndOverlongQueriesWithoutCallingTheModel(t *testing.T) {
	for _, text := range []string{"", "   ", strings.Repeat("a", maxQueryRunes+1)} {
		service, sent := assistantAnswering(t, "end_turn", `{}`)
		if _, err := service.Interpret(context.Background(), Query{Text: text}); !errors.Is(err, ErrInvalidQuery) {
			t.Errorf("err = %v, want ErrInvalidQuery", err)
		}
		if *sent != "" {
			t.Errorf("the model was called for %d characters", len(text))
		}
	}
}

func TestInterpretReportsAnAnswerItCannotUse(t *testing.T) {
	nothing := `{"place":"","check_in":"","check_out":"","flexible_length":"","flexible_months":[],"adults":0,"children":0,"infants":0,"pets":0,"min_nightly_usd":0,"max_nightly_usd":0,"stay_type":"any","amenities":[],"unmatched":["tell me a joke"]}`
	cases := map[string]struct{ stopReason, text string }{
		"nothing to search for": {"end_turn", nothing},
		"not JSON":              {"end_turn", "sure thing"},
		"refused":               {"refusal", ""},
		"cut off":               {"max_tokens", `{"place":`},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			service, _ := assistantAnswering(t, test.stopReason, test.text)
			_, err := service.Interpret(context.Background(), Query{Text: "hello"})
			if !errors.Is(err, ErrNotUnderstood) {
				t.Fatalf("err = %v, want ErrNotUnderstood", err)
			}
		})
	}
}
