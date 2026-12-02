package payments

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

func TestOnlyIDCheckBookingsAskTheBankForAChallenge(t *testing.T) {
	for level, want := range map[string]bool{"": false, "basic": false, "id_check": true} {
		quote := pricedQuote()
		quote.VerificationLevel = level
		store := &fakeStore{quote: quote}
		intents := &fakeIntents{}
		if _, err := newService(store, intents, fakeParser{}).StartCheckout(context.Background(), uuid.New(), quote.BookingID); err != nil {
			t.Fatalf("%q: %v", level, err)
		}
		if len(intents.params) != 1 || intents.params[0].ChallengeCard != want {
			t.Fatalf("%q: intent params = %+v, want challenge %v", level, intents.params, want)
		}
		// A challenged hold is a different Stripe request, so it can't reuse
		// an unchallenged one's idempotency key.
		challenged := len(intents.params[0].IdempotencyKey) > 4 && intents.params[0].IdempotencyKey[len(intents.params[0].IdempotencyKey)-4:] == "-3ds"
		if challenged != want {
			t.Fatalf("%q: idempotency key %q", level, intents.params[0].IdempotencyKey)
		}
	}
}

type fingerprintParser struct {
	fakeParser
	fingerprint string
	err         error
	asked       *int
}

func (parser fingerprintParser) CardFingerprint(context.Context, string) (string, error) {
	*parser.asked++
	return parser.fingerprint, parser.err
}

type cardLog struct {
	accounts     []uuid.UUID
	fingerprints []string
}

func (log *cardLog) RecordCard(_ context.Context, accountID uuid.UUID, fingerprint string) {
	log.accounts = append(log.accounts, accountID)
	log.fingerprints = append(log.fingerprints, fingerprint)
}

func TestAHeldCardIsRecordedForBanMatching(t *testing.T) {
	guest := uuid.New()
	for _, tc := range []struct {
		name      string
		eventType string
		err       error
		want      int
	}{
		{"a hold records the card", EventAuthorized, nil, 1},
		{"a capture doesn't look again", EventSucceeded, nil, 0},
		{"a Stripe error records nothing and doesn't fail the webhook", EventAuthorized, errors.New("stripe down"), 0},
	} {
		t.Run(tc.name, func(t *testing.T) {
			asked := 0
			parser := fingerprintParser{
				fakeParser:  fakeParser{event: Event{Type: tc.eventType, IntentID: "pi_1", GuestID: guest}},
				fingerprint: "fp_123", err: tc.err, asked: &asked,
			}
			log := &cardLog{}
			service := NewPaymentService(&fakeStore{}, &fakeIntents{}, parser, Config{}).WithCardRecorder(log)
			if err := service.HandleWebhook(context.Background(), "sig", []byte("{}")); err != nil {
				t.Fatal(err)
			}
			if len(log.accounts) != tc.want || (tc.want == 1 && (log.accounts[0] != guest || log.fingerprints[0] != "fp_123")) {
				t.Fatalf("recorded %+v", log)
			}
		})
	}
}
