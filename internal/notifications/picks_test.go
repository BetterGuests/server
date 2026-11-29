package notifications

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/google/uuid"
)

type picksStub struct {
	digests  []Digest
	attempts map[uuid.UUID]bool
}

func (stub *picksStub) PicksDue(context.Context, int) ([]Digest, error) { return stub.digests, nil }

func (stub *picksStub) RecordPicksAttempt(_ context.Context, id uuid.UUID, delivered bool) error {
	stub.attempts[id] = delivered
	return nil
}

func TestThePicksEmailCarriesAWayOutAndOurPostalAddress(t *testing.T) {
	listingID, token := uuid.New(), uuid.New()
	digest := Digest{AccountID: uuid.New(), Unsubscribe: token, Picks: []Pick{{
		ListingID: listingID, Title: "Desert House", City: "Phoenix", Region: "AZ", NightlyCents: 18000, Currency: "USD", HasPhoto: true,
	}}}
	for _, apiURL := range []string{"", "https://api.example.com"} {
		picks := &picksStub{digests: []Digest{digest}, attempts: map[uuid.UUID]bool{}}
		sender := &senderStub{}
		service := NewMailService(&mailQueueStub{attempts: map[uuid.UUID]bool{}}, sender, addressStub{}, "https://app.example.com").
			WithUnsubscribeLinks(apiURL).WithPicks(picks)

		if _, err := service.SendDue(context.Background()); err != nil {
			t.Fatal(err)
		}

		if apiURL == "" {
			if len(sender.sent) != 0 || len(picks.attempts) != 0 {
				t.Fatalf("marketing must wait for an unsubscribe link: %+v", sender.sent)
			}
			continue
		}
		message := sender.sent[0]
		if !strings.Contains(message.UnsubscribeURL, "category=picks") || !picks.attempts[digest.AccountID] {
			t.Fatalf("message = %+v attempts = %v", message, picks.attempts)
		}
		for _, wanted := range []string{"Desert House", "$180.00 a night", "https://app.example.com/stays/" + listingID.String(), "9039 Cross Park Dr. 30086", "Stop these emails"} {
			if !strings.Contains(message.HTML, wanted) || !strings.Contains(message.Text, wanted) {
				t.Errorf("email is missing %q", wanted)
			}
		}
	}
}

type preferenceStub struct{ saved []string }

func (stub *preferenceStub) Preferences(context.Context, uuid.UUID) (EmailPreferences, error) {
	return EmailPreferences{}, nil
}

func (stub *preferenceStub) SavePreferences(context.Context, uuid.UUID, EmailPreferences) error {
	return nil
}

func (stub *preferenceStub) SaveInterest(_ context.Context, _ uuid.UUID, kind, subject string) error {
	stub.saved = append(stub.saved, kind+":"+subject)
	return nil
}

func TestAnInterestIsExactlyOnePlaceOrOneStay(t *testing.T) {
	stay := uuid.New()
	cases := []struct {
		name     string
		interest Interest
		saved    string
	}{
		{"a place is tidied", Interest{Place: "  Phoenix, AZ "}, "search:phoenix, az"},
		{"a stay", Interest{ListingID: stay}, "view:" + stay.String()},
		{"nothing", Interest{Place: "   "}, ""},
		{"both", Interest{Place: "Phoenix", ListingID: stay}, ""},
		{"too long", Interest{Place: strings.Repeat("a", maxPlaceBytes+1)}, ""},
	}
	for _, test := range cases {
		t.Run(test.name, func(t *testing.T) {
			store := &preferenceStub{}
			err := NewEmailPreferenceService(store).RecordInterest(context.Background(), uuid.New(), test.interest)
			if test.saved == "" {
				if !errors.Is(err, ErrInvalidInterest) || len(store.saved) != 0 {
					t.Fatalf("err = %v saved = %v", err, store.saved)
				}
				return
			}
			if err != nil || len(store.saved) != 1 || store.saved[0] != test.saved {
				t.Fatalf("err = %v saved = %v", err, store.saved)
			}
		})
	}
}
