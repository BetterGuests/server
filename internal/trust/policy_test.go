package trust

import (
	"slices"
	"strings"
	"testing"
	"time"
)

// ready is a returning guest with every basic done and nothing risky.
func ready() Facts {
	return Facts{PhoneVerified: true, AgreementCurrent: true, CompletedStays: 2, TotalCents: 40_000, Nights: 2, DaysUntilStart: 10}
}

func TestEachTriggerFiresExactlyAtItsLimit(t *testing.T) {
	limits := DefaultThresholds
	for _, tc := range []struct {
		name    string
		change  func(*Facts)
		trigger Trigger // "" = no trigger
	}{
		{"nothing risky", func(*Facts) {}, ""},
		{"total one cent under the limit", func(f *Facts) { f.TotalCents = limits.TotalCents - 1 }, ""},
		{"total at the limit", func(f *Facts) { f.TotalCents = limits.TotalCents }, TriggerHighTotal},
		{"one night under the long-stay limit", func(f *Facts) { f.Nights = limits.Nights - 1 }, ""},
		{"long stay at the limit", func(f *Facts) { f.Nights = limits.Nights }, TriggerLongStay},
		{"first stay, two days out", func(f *Facts) { f.CompletedStays = 0; f.DaysUntilStart = 2 }, ""},
		{"first stay, tomorrow", func(f *Facts) { f.CompletedStays = 0; f.DaysUntilStart = 1 }, TriggerFirstStaySoon},
		{"first stay, today", func(f *Facts) { f.CompletedStays = 0; f.DaysUntilStart = 0 }, TriggerFirstStaySoon},
		{"returning guest, today", func(f *Facts) { f.DaysUntilStart = 0 }, ""},
		{"host requires ID", func(f *Facts) { f.HostRequiresID = true }, TriggerHostRequires},
		{"team flag", func(f *Facts) { f.TeamRequiresID = true }, TriggerTeamFlag},
		{"phone or card on another account", func(f *Facts) { f.SharedIdentifier = true }, TriggerSharedPhone},
	} {
		t.Run(tc.name, func(t *testing.T) {
			facts := ready()
			tc.change(&facts)
			decision := Evaluate(facts, limits)
			if tc.trigger == "" {
				if decision.Level != LevelBasic || len(decision.Triggers) != 0 || !decision.Ready() {
					t.Fatalf("decision = %+v, want basic and ready", decision)
				}
				return
			}
			if decision.Level != LevelIDCheck || !slices.Equal(decision.Triggers, []Trigger{tc.trigger}) {
				t.Fatalf("decision = %+v, want %s", decision, tc.trigger)
			}
			if !slices.Equal(decision.Missing, []Step{StepIDCheck}) {
				t.Fatalf("missing = %v, want the ID check", decision.Missing)
			}
			facts.IDVerified = true
			if !Evaluate(facts, limits).Ready() {
				t.Fatal("a verified guest should be able to book")
			}
		})
	}
}

func TestBasicsAreAlwaysRequiredAndListedInOrder(t *testing.T) {
	decision := Evaluate(Facts{TotalCents: 40_000, Nights: 2, DaysUntilStart: 10, CompletedStays: 1}, DefaultThresholds)
	if !slices.Equal(decision.Missing, []Step{StepPhone, StepAgreement}) || decision.Ready() {
		t.Fatalf("decision = %+v", decision)
	}
	// An ID check doesn't replace the basics.
	decision = Evaluate(Facts{IDVerified: true, CompletedStays: 1, DaysUntilStart: 10}, DefaultThresholds)
	if !slices.Equal(decision.Missing, []Step{StepPhone, StepAgreement}) {
		t.Fatalf("missing = %v", decision.Missing)
	}
}

func TestALinkToABannedAccountBlocksEvenAVerifiedGuest(t *testing.T) {
	facts := ready()
	facts.IDVerified, facts.LinkedToBan = true, true
	decision := Evaluate(facts, DefaultThresholds)
	if !decision.Blocked || decision.Ready() {
		t.Fatalf("decision = %+v", decision)
	}
}

func TestTriggersNeverUsePersonalTraits(t *testing.T) {
	// The policy's inputs are the whole contract: a new field must be a fact
	// about the booking, the listing or the account's history here, never
	// age, location, name or any other personal trait (fair-housing and
	// public-accommodation rules). This lists them so a change is reviewed.
	want := "PhoneVerified AgreementCurrent IDVerified CompletedStays TeamRequiresID SharedIdentifier LinkedToBan HostRequiresID TotalCents Nights DaysUntilStart"
	got := strings.Join(fieldNames(Facts{}), " ")
	if got != want {
		t.Fatalf("Facts fields changed:\n got %s\nwant %s\nReview the new input against docs/trust/COMPLIANCE.md before updating this test.", got, want)
	}
}

func TestDaysBetweenUsesCalendarDates(t *testing.T) {
	late := time.Date(2026, 12, 1, 23, 59, 0, 0, time.UTC)
	if days := daysBetween(late, time.Date(2026, 12, 2, 0, 0, 0, 0, time.UTC)); days != 1 {
		t.Fatalf("days = %d", days)
	}
	chicago, _ := time.LoadLocation("America/Chicago")
	// 11 pm in Chicago on Dec 1 is already Dec 2 in UTC; the listing's own date counts.
	now := time.Date(2026, 12, 1, 23, 0, 0, 0, chicago)
	if got := today(now, "America/Chicago"); got.Day() != 1 {
		t.Fatalf("today = %v", got)
	}
}
