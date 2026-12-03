package guesttier

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

func verifiedFacts(stays, reviews int, average float64, cancellations int) Facts {
	return Facts{IDVerified: true, CompletedStays: stays, ReviewCount: reviews, AverageRating: average, RecentCancellations: cancellations}
}

func TestTierFor(t *testing.T) {
	banned := verifiedFacts(10, 5, 5, 0)
	banned.Banned = true
	unverified := verifiedFacts(10, 5, 5, 0)
	unverified.IDVerified = false
	cases := []struct {
		name  string
		facts Facts
		want  Tier
	}{
		{"nothing known", Facts{}, New},
		{"banned with a perfect record", banned, New},
		{"no verified ID with a perfect record", unverified, New},
		{"verified but no completed stay", verifiedFacts(0, 0, 0, 0), New},
		{"one stay and no reviews", verifiedFacts(1, 0, 0, 0), Good},
		{"one stay with a fair review", verifiedFacts(1, 1, 3, 0), Good},
		{"one stay with a poor review", verifiedFacts(1, 1, 2.5, 0), New},
		{"good stays but three recent cancellations", verifiedFacts(9, 5, 5, 3), New},
		{"two recent cancellations still good", verifiedFacts(2, 2, 5, 2), Good},
		{"three stays but only one review", verifiedFacts(3, 1, 5, 0), Good},
		{"three stays and two reviews just under 4.5", verifiedFacts(3, 2, 4.49, 0), Good},
		{"three stays and two reviews at 4.5", verifiedFacts(3, 2, 4.5, 0), Great},
		{"great record with one recent cancellation", verifiedFacts(5, 4, 4.9, 1), Good},
		{"seven stays with a perfect average", verifiedFacts(7, 7, 5, 0), Great},
		{"eight stays at 4.79", verifiedFacts(8, 8, 4.79, 0), Great},
		{"eight stays at 4.8", verifiedFacts(8, 8, 4.8, 0), Top},
		{"eight stays with a perfect average but one cancellation", verifiedFacts(8, 8, 5, 1), Good},
		{"eight stays with one review", verifiedFacts(8, 1, 5, 0), Good},
	}
	for _, testCase := range cases {
		if got := TierFor(testCase.facts); got != testCase.want {
			t.Errorf("%s: got %q, want %q", testCase.name, got, testCase.want)
		}
	}
}

type factsStub struct {
	facts Facts
	err   error
}

func (stub factsStub) Facts(context.Context, uuid.UUID) (Facts, error) { return stub.facts, stub.err }

type verifierStub struct {
	current bool
	err     error
}

func (stub verifierStub) CurrentVerificationID(context.Context, uuid.UUID) (uuid.UUID, bool, error) {
	return uuid.New(), stub.current, stub.err
}

func TestTierOfUsesTheCurrentIDCheck(t *testing.T) {
	facts := verifiedFacts(9, 9, 5, 0)
	cases := []struct {
		name     string
		verified verifierStub
		want     Tier
	}{
		{"current ID check", verifierStub{current: true}, Top},
		{"expired ID check", verifierStub{current: false}, New},
	}
	for _, testCase := range cases {
		service := NewGuestTierService(factsStub{facts: facts}, testCase.verified)
		got, err := service.TierOf(context.Background(), uuid.New())
		if err != nil || got != testCase.want {
			t.Errorf("%s: got %q, %v", testCase.name, got, err)
		}
	}
}

func TestTierOfFailsWhenFactsCannotBeRead(t *testing.T) {
	service := NewGuestTierService(factsStub{err: errors.New("down")}, verifierStub{current: true})
	if _, err := service.TierOf(context.Background(), uuid.New()); err == nil {
		t.Fatal("expected an error")
	}
	service = NewGuestTierService(factsStub{}, verifierStub{err: errors.New("down")})
	if _, err := service.TierOf(context.Background(), uuid.New()); err == nil {
		t.Fatal("expected an error")
	}
}
