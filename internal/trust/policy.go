// Package trust decides what a guest must do before a booking: the basics
// every guest gives (a verified mobile number and the guest agreement) and,
// only when a booking's risk calls for it, the in-house ID check. Every
// decision is made here, on the server; the website only shows the steps.
// See docs/trust/PROGRESSIVE_VERIFICATION.md.
package trust

import (
	"slices"
	"time"
)

// AgreementVersion names the guest agreement text the website shows. Change
// it whenever the wording changes; guests then accept the new version.
const AgreementVersion = "guest-agreement-2026-11-30"

// Level is how much verification a booking needs.
type Level string

const (
	LevelBasic   Level = "basic"    // verified phone + guest agreement
	LevelIDCheck Level = "id_check" // basics + a current in-house ID check
)

// Step is something the guest still has to do.
type Step string

const (
	StepPhone     Step = "phone"
	StepAgreement Step = "agreement"
	StepIDCheck   Step = "id_check"
)

// Trigger is why a booking needs the ID check. Triggers use only the
// booking, the listing and the account's own history on BetterGuests: never
// age, location or any other personal trait.
type Trigger string

const (
	TriggerHostRequires  Trigger = "host_requires_id"
	TriggerHighTotal     Trigger = "high_total"
	TriggerLongStay      Trigger = "long_stay"
	TriggerFirstStaySoon Trigger = "first_stay_last_minute"
	TriggerTeamFlag      Trigger = "team_requires_id"
	TriggerSharedPhone   Trigger = "shared_identifier"
)

// Thresholds are the trigger limits. Starting points, to tune from real
// bookings (docs/trust/PROGRESSIVE_VERIFICATION.md, "Tuning").
type Thresholds struct {
	TotalCents     int // a booking total at or above this needs the ID check
	Nights         int // a stay of at least this many nights needs it
	LastMinuteDays int // a first stay starting within this many days needs it
}

var DefaultThresholds = Thresholds{TotalCents: 150_000, Nights: 14, LastMinuteDays: 1}

// Facts are what the policy needs about one guest and one booking request.
type Facts struct {
	PhoneVerified    bool
	AgreementCurrent bool
	IDVerified       bool // a current, unrevoked ID check (in-house or legacy)
	CompletedStays   int
	TeamRequiresID   bool
	SharedIdentifier bool // a phone or card also on another account
	LinkedToBan      bool // a phone or card on a banned account
	HostRequiresID   bool
	TotalCents       int
	Nights           int
	DaysUntilStart   int // calendar days from today to check-in, in the listing's time zone
}

// Decision is the policy's answer. Blocked means the booking is refused
// outright; Missing lists the steps the guest still needs, in order.
type Decision struct {
	Level    Level     `json:"level"`
	Triggers []Trigger `json:"triggers"`
	Missing  []Step    `json:"missing"`
	Blocked  bool      `json:"blocked"`
}

// Ready reports whether the guest may book now.
func (decision Decision) Ready() bool { return !decision.Blocked && len(decision.Missing) == 0 }

// Evaluate applies the rules. It is pure: same facts, same answer.
func Evaluate(facts Facts, limits Thresholds) Decision {
	decision := Decision{Level: LevelBasic, Triggers: []Trigger{}, Missing: []Step{}}
	if facts.LinkedToBan {
		decision.Blocked = true
		return decision
	}
	add := func(trigger Trigger, applies bool) {
		if applies && !slices.Contains(decision.Triggers, trigger) {
			decision.Triggers = append(decision.Triggers, trigger)
		}
	}
	add(TriggerHostRequires, facts.HostRequiresID)
	add(TriggerHighTotal, limits.TotalCents > 0 && facts.TotalCents >= limits.TotalCents)
	add(TriggerLongStay, limits.Nights > 0 && facts.Nights >= limits.Nights)
	add(TriggerFirstStaySoon, facts.CompletedStays == 0 && facts.DaysUntilStart <= limits.LastMinuteDays)
	add(TriggerTeamFlag, facts.TeamRequiresID)
	add(TriggerSharedPhone, facts.SharedIdentifier)
	if len(decision.Triggers) > 0 {
		decision.Level = LevelIDCheck
	}
	if !facts.PhoneVerified {
		decision.Missing = append(decision.Missing, StepPhone)
	}
	if !facts.AgreementCurrent {
		decision.Missing = append(decision.Missing, StepAgreement)
	}
	if decision.Level == LevelIDCheck && !facts.IDVerified {
		decision.Missing = append(decision.Missing, StepIDCheck)
	}
	return decision
}

// daysBetween counts calendar days from today to day, both as dates.
func daysBetween(today, day time.Time) int {
	from := time.Date(today.Year(), today.Month(), today.Day(), 0, 0, 0, 0, time.UTC)
	to := time.Date(day.Year(), day.Month(), day.Day(), 0, 0, 0, 0, time.UTC)
	return int(to.Sub(from).Hours() / 24)
}
