package payments

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/google/uuid"
)

var (
	ErrBookingNotFound     = errors.New("booking not found")
	ErrBookingNotPayable   = errors.New("booking is not awaiting payment")
	ErrListingUnpriced     = errors.New("listing has no nightly price")
	ErrAlreadyPaid         = errors.New("booking is already paid")
	ErrInvalidSignature    = errors.New("invalid webhook signature")
	ErrInvalidPayload      = errors.New("invalid webhook payload")
	ErrPaymentNotFound     = errors.New("payment not found")
	ErrMissingCredentials  = errors.New("stripe credentials are required")
	ErrNoAuthorizedPayment = errors.New("no authorized payment for this booking")
)

const (
	defaultCurrency  = "usd"
	bookingRequested = "requested"
	bookingApproved  = "pending"
	bookingEventKind = "booking"
)

type bookingEvent struct {
	BookingID uuid.UUID `json:"booking_id"`
	Status    string    `json:"status"`
}

type PaymentService struct {
	checkouts  checkoutTurns
	store      Store
	intents    IntentCreator
	parser     EventParser
	controller IntentController
	refunds    RefundReader
	publisher  Publisher
	cards      CardRecorder
	currency   string
	now        func() time.Time
	newID      func() uuid.UUID
}

func ConfigFromEnv() (Config, error) {
	return configFromLookup(os.Getenv)
}

func configFromLookup(lookup func(string) string) (Config, error) {
	config := Config{
		SecretKey:     strings.TrimSpace(lookup("STRIPE_SECRET_KEY")),
		WebhookSecret: strings.TrimSpace(lookup("STRIPE_WEBHOOK_SECRET")),
		Currency:      defaultCurrency,
	}
	if config.SecretKey == "" || config.WebhookSecret == "" {
		return Config{}, ErrMissingCredentials
	}
	return config, nil
}

func NewPaymentService(store Store, intents IntentCreator, parser EventParser, config Config) *PaymentService {
	currency := config.Currency
	if currency == "" {
		currency = defaultCurrency
	}
	return &PaymentService{
		store:    store,
		intents:  intents,
		parser:   parser,
		currency: currency,
		now:      time.Now,
		newID:    uuid.New,
	}
}

func (service *PaymentService) WithController(controller IntentController) *PaymentService {
	service.controller = controller
	return service
}

func (service *PaymentService) WithRefundReader(refunds RefundReader) *PaymentService {
	service.refunds = refunds
	return service
}

// CardRecorder keeps a keyed hash of a held card's fingerprint, so a banned
// guest's card is recognized on a new account (internal/trust).
type CardRecorder interface {
	RecordCard(ctx context.Context, accountID uuid.UUID, fingerprint string)
}

// cardFingerprinter is implemented by gateways that can read the card
// behind a payment (StripeGateway).
type cardFingerprinter interface {
	CardFingerprint(ctx context.Context, intentID string) (string, error)
}

func (service *PaymentService) WithCardRecorder(cards CardRecorder) *PaymentService {
	service.cards = cards
	return service
}

func (service *PaymentService) recordCard(ctx context.Context, event Event) {
	if service.cards == nil {
		return
	}
	reader, ok := service.parser.(cardFingerprinter)
	if !ok {
		return
	}
	fingerprint, err := reader.CardFingerprint(ctx, event.IntentID)
	if err != nil || fingerprint == "" {
		if err != nil {
			slog.Warn("Could not read the card behind a hold", "error", err)
		}
		return
	}
	service.cards.RecordCard(ctx, event.GuestID, fingerprint)
}

func (service *PaymentService) WithPublisher(publisher Publisher) *PaymentService {
	service.publisher = publisher
	return service
}

func (service *PaymentService) Capture(ctx context.Context, actorID, bookingID uuid.UUID) error {
	hold, found, err := service.store.HoldForBooking(ctx, actorID, bookingID)
	if err != nil {
		return err
	}
	if !found || hold.Status != StatusAuthorized {
		return ErrNoAuthorizedPayment
	}
	status, err := service.controller.Capture(ctx, hold.IntentID)
	if err != nil {
		return err
	}
	if status == StatusSucceeded {
		service.recordCharge(ctx, bookingID, hold)
	}
	return nil
}

func (service *PaymentService) recordCharge(ctx context.Context, bookingID uuid.UUID, hold PaymentHold) {
	if err := service.store.ApplyOutcome(ctx, hold.GuestID, hold.IntentID, StatusSucceeded, service.now().UTC()); err != nil {
		slog.Warn("Record captured payment, leaving it to the Stripe webhook", "error", err, "booking_id", bookingID)
	}
}

func (service *PaymentService) Released(ctx context.Context, actorID, bookingID uuid.UUID) (bool, error) {
	hold, found, err := service.store.HoldForBooking(ctx, actorID, bookingID)
	if err != nil || !found || service.controller == nil {
		return false, err
	}
	intent, exists, err := service.controller.Lookup(ctx, hold.IntentID)
	if err != nil || !exists {
		return false, err
	}
	return intent.Status == StatusCanceled, nil
}

func (service *PaymentService) Release(ctx context.Context, actorID, bookingID uuid.UUID) error {
	hold, found, err := service.store.HoldForBooking(ctx, actorID, bookingID)
	if err != nil || !found {
		return err
	}
	if hold.Status != StatusAuthorized && hold.Status != StatusPending && hold.Status != StatusFailed {
		return nil
	}
	return service.controller.Cancel(ctx, hold.IntentID)
}

func (service *PaymentService) StartCheckout(ctx context.Context, guestID, bookingID uuid.UUID) (CheckoutResult, error) {
	done := service.checkouts.wait(checkoutKey{guestID: guestID, bookingID: bookingID})
	defer done()

	quote, err := service.store.QuoteBooking(ctx, guestID, bookingID)
	if err != nil {
		return CheckoutResult{}, err
	}
	holdOnly := quote.BookingStatus == bookingRequested
	if !holdOnly && quote.BookingStatus != bookingApproved {
		return CheckoutResult{}, ErrBookingNotPayable
	}
	today, err := stays.DateIn(service.now(), quote.TimeZone)
	if err != nil {
		return CheckoutResult{}, err
	}
	if tooLateToPay(quote, holdOnly, today) {
		return CheckoutResult{}, ErrBookingNotPayable
	}
	if quote.StayCents <= 0 {
		return CheckoutResult{}, ErrListingUnpriced
	}

	existing, found, err := service.store.ExistingPayment(ctx, guestID, bookingID)
	if err != nil {
		return CheckoutResult{}, fmt.Errorf("look up payment: %w", err)
	}
	if found && (existing.Status == StatusSucceeded || existing.Status == StatusAuthorized) {
		return CheckoutResult{}, ErrAlreadyPaid
	}

	amount := quote.StayCents + quote.CleaningFeeCents
	request := IntentParams{
		AmountCents:    amount,
		Currency:       service.currency,
		BookingID:      bookingID,
		GuestID:        guestID,
		IdempotencyKey: "booking-" + bookingID.String() + "-" + fmt.Sprint(amount) + "-" + fmt.Sprint(holdOnly),
		ManualCapture:  holdOnly,
		ChallengeCard:  quote.VerificationLevel == "id_check",
	}
	if request.ChallengeCard {
		request.IdempotencyKey += "-3ds"
	}
	var earlier IntentState
	reusable := false
	if found && service.controller != nil {
		earlier, reusable, err = service.settleEarlierIntent(ctx, existing, request)
		if err != nil {
			return CheckoutResult{}, err
		}
		if !reusable {
			request.IdempotencyKey += "-after-" + existing.StripePaymentIntentID
		}
	}

	intent := earlier.Intent
	if !reusable {
		intent, err = service.intents.CreateIntent(ctx, request)
		if err != nil {
			return CheckoutResult{}, fmt.Errorf("create payment intent: %w", err)
		}
	}

	if !found || existing.StripePaymentIntentID != intent.ID {
		now := service.now().UTC()
		err = service.store.CreatePayment(ctx, Payment{
			ID:                    service.newID(),
			BookingID:             bookingID,
			GuestID:               guestID,
			HostID:                quote.HostID,
			StripePaymentIntentID: intent.ID,
			AmountCents:           amount,
			Currency:              service.currency,
			Status:                StatusPending,
			CreatedAt:             now,
			UpdatedAt:             now,
		})
		if err != nil {
			if errors.Is(err, ErrAlreadyPaid) {
				service.abandon(ctx, intent.ID, bookingID)
			}
			return CheckoutResult{}, fmt.Errorf("record payment: %w", err)
		}
	}
	if err := service.confirmStillPayable(ctx, guestID, bookingID, intent.ID); err != nil {
		return CheckoutResult{}, err
	}

	return CheckoutResult{
		PaymentIntentID:  intent.ID,
		ClientSecret:     intent.ClientSecret,
		AmountCents:      amount,
		CleaningFeeCents: quote.CleaningFeeCents,
		Currency:         service.currency,
	}, nil
}

func (service *PaymentService) confirmStillPayable(ctx context.Context, guestID, bookingID uuid.UUID, intentID string) error {
	quote, err := service.store.QuoteBooking(ctx, guestID, bookingID)
	if err != nil {
		return err
	}
	if quote.BookingStatus == bookingRequested || quote.BookingStatus == bookingApproved {
		return nil
	}
	service.abandon(ctx, intentID, bookingID)
	return ErrBookingNotPayable
}

func (service *PaymentService) abandon(ctx context.Context, intentID string, bookingID uuid.UUID) {
	if service.controller == nil {
		return
	}
	if err := service.controller.Cancel(ctx, intentID); err != nil {
		slog.Error("Cancel a payment that cannot be used", "error", err, "booking_id", bookingID, "intent_id", intentID)
	}
}

func (service *PaymentService) returnReplacedCharge(ctx context.Context, event Event) error {
	if service.controller == nil || event.BookingID == uuid.Nil {
		return nil
	}
	current, found, err := service.store.ExistingPayment(ctx, event.GuestID, event.BookingID)
	if err != nil {
		return fmt.Errorf("look up current payment: %w", err)
	}
	if !found || current.StripePaymentIntentID == event.IntentID {
		return nil
	}
	return service.returnCharge(ctx, event, "replaced payment")
}

func (service *PaymentService) returnStrandedCharge(ctx context.Context, event Event) error {
	if service.controller == nil || event.BookingID == uuid.Nil {
		return nil
	}
	stranded, err := service.store.ChargeStranded(ctx, event.GuestID, event.BookingID, event.IntentID)
	if err != nil || !stranded {
		return err
	}
	return service.returnCharge(ctx, event, "cancelled booking")
}

func (service *PaymentService) returnCharge(ctx context.Context, event Event, reason string) error {
	if err := service.controller.ReturnCharge(ctx, event.IntentID, event.BookingID); err != nil {
		return fmt.Errorf("return charge on %s: %w", reason, err)
	}
	slog.Error("Returned a charge that should not have happened", "reason", reason, "booking_id", event.BookingID, "intent_id", event.IntentID)
	return nil
}

func (service *PaymentService) settleEarlierIntent(ctx context.Context, existing Payment, request IntentParams) (IntentState, bool, error) {
	earlier, exists, err := service.controller.Lookup(ctx, existing.StripePaymentIntentID)
	if err != nil {
		return IntentState{}, false, fmt.Errorf("look up earlier payment intent: %w", err)
	}
	if !exists {
		return IntentState{}, false, nil
	}
	switch earlier.Status {
	case StatusAuthorized, StatusSucceeded:
		if err := service.store.ApplyOutcome(ctx, request.GuestID, earlier.ID, earlier.Status, service.now().UTC()); err != nil {
			return IntentState{}, false, fmt.Errorf("record earlier payment: %w", err)
		}
		return IntentState{}, false, ErrAlreadyPaid
	case StatusProcessing:
		return IntentState{}, false, ErrAlreadyPaid
	case StatusCanceled:
		return IntentState{}, false, nil
	}
	if stillFits(earlier, request) {
		return earlier, true, nil
	}
	if err := service.controller.Cancel(ctx, earlier.ID); err != nil {
		return IntentState{}, false, fmt.Errorf("cancel earlier payment intent: %w", err)
	}
	return IntentState{}, false, nil
}

func stillFits(earlier IntentState, request IntentParams) bool {
	return earlier.AmountCents == request.AmountCents && earlier.ManualCapture == request.ManualCapture
}

func (service *PaymentService) releaseReplacedHold(ctx context.Context, event Event) error {
	if service.controller == nil || event.BookingID == uuid.Nil {
		return nil
	}
	current, found, err := service.store.ExistingPayment(ctx, event.GuestID, event.BookingID)
	if err != nil {
		return fmt.Errorf("look up current payment: %w", err)
	}
	if !found || current.StripePaymentIntentID == event.IntentID {
		return nil
	}
	if err := service.controller.Cancel(ctx, event.IntentID); err != nil {
		return fmt.Errorf("release replaced hold: %w", err)
	}
	slog.Warn("Released a card hold on a replaced payment", "booking_id", event.BookingID, "intent_id", event.IntentID)
	return nil
}

func (service *PaymentService) HandleWebhook(ctx context.Context, signature string, body []byte) error {
	event, err := service.parser.ParseEvent(body, signature)
	if err != nil {
		return err
	}
	if isDisputeEvent(event.Type) {
		return service.recordDispute(ctx, event)
	}
	if isRefundEvent(event.Type) {
		return service.recordRefund(ctx, event)
	}
	status, relevant := statusForEvent(event.Type)
	if !relevant {
		return nil
	}
	if event.IntentID == "" {
		return missingFromEvent(event, "payment intent id")
	}
	if event.GuestID == uuid.Nil {
		slog.Info("Ignoring a Stripe event for a payment without booking metadata", "event_id", event.ID, "type", event.Type)
		return nil
	}
	err = service.store.ApplyOutcome(ctx, event.GuestID, event.IntentID, status, event.OccurredAt)
	if errors.Is(err, ErrPaymentNotFound) {
		reportUnmatched(ctx, event, status)
		if status == StatusAuthorized {
			return service.releaseReplacedHold(ctx, event)
		}
		if status == StatusSucceeded {
			return service.returnReplacedCharge(ctx, event)
		}
		return nil
	}
	if err != nil {
		return err
	}
	if status == StatusSucceeded {
		if err := service.returnStrandedCharge(ctx, event); err != nil {
			return err
		}
	}
	if status == StatusAuthorized {
		service.recordCard(ctx, event)
	}
	service.announce(ctx, event, status)
	return nil
}

func (service *PaymentService) recordDispute(ctx context.Context, event Event) error {
	if event.Dispute == nil || event.Dispute.ID == "" {
		return missingFromEvent(event, "dispute id")
	}
	if event.Dispute.IntentID == "" {
		slog.Warn("Ignoring a Stripe dispute without a payment intent", "event_id", event.ID, "dispute_id", event.Dispute.ID)
		return nil
	}
	matched, err := service.store.RecordDispute(ctx, *event.Dispute, event.OccurredAt)
	if err != nil {
		return err
	}
	if !matched {
		slog.Error("Stripe dispute matches no recorded payment", "event_id", event.ID, "dispute_id", event.Dispute.ID, "intent_id", event.Dispute.IntentID)
	}
	return nil
}

func missingFromEvent(event Event, field string) error {
	return fmt.Errorf("%w: %s event %s has no %s", ErrInvalidPayload, event.Type, event.ID, field)
}

func isDisputeEvent(eventType string) bool {
	return eventType == EventDisputeCreated || eventType == EventDisputeUpdated || eventType == EventDisputeClosed
}

func (service *PaymentService) recordRefund(ctx context.Context, event Event) error {
	if event.Refund == nil || event.Refund.ID == "" {
		return missingFromEvent(event, "refund id")
	}
	if event.Refund.IntentID == "" {
		slog.Warn("Ignoring a Stripe refund without a payment intent", "event_id", event.ID, "refund_id", event.Refund.ID)
		return nil
	}
	matched, err := service.store.RecordRefund(ctx, *event.Refund)
	if err != nil {
		return err
	}
	if !matched {
		slog.Warn("Stripe refund matches no recorded payment", "event_id", event.ID, "refund_id", event.Refund.ID, "intent_id", event.Refund.IntentID)
	}
	return nil
}

func isRefundEvent(eventType string) bool {
	return eventType == EventRefundCreated || eventType == EventRefundUpdated || eventType == EventRefundFailed
}

func (service *PaymentService) RecheckUnconfirmed(ctx context.Context) (int, error) {
	if service.controller == nil {
		return 0, nil
	}
	waiting, err := service.store.UnconfirmedPayments(ctx, recheckBatchSize)
	if err != nil {
		return 0, fmt.Errorf("list unconfirmed payments: %w", err)
	}
	corrected := 0
	var failures []error
	for _, payment := range waiting {
		changed, err := service.recheck(ctx, payment)
		if err != nil {
			failures = append(failures, fmt.Errorf("recheck booking %s: %w", payment.BookingID, err))
		}
		if changed {
			corrected++
		}
	}
	return corrected, errors.Join(failures...)
}

func (service *PaymentService) recheck(ctx context.Context, payment UnconfirmedPayment) (bool, error) {
	if err := service.store.MarkPaymentRechecked(ctx, payment.IntentID); err != nil {
		return false, err
	}
	state, exists, err := service.controller.Lookup(ctx, payment.IntentID)
	if err != nil || !exists || !isDecided(state.Status) || state.Status == payment.Status {
		return false, err
	}
	if err := service.store.ApplyOutcome(ctx, payment.GuestID, payment.IntentID, state.Status, service.now().UTC()); err != nil {
		return false, err
	}
	slog.Warn("Corrected a payment that Stripe had already decided", "booking_id", payment.BookingID, "status", state.Status)
	decided := Event{BookingID: payment.BookingID, GuestID: payment.GuestID, IntentID: payment.IntentID}
	if state.Status == StatusSucceeded {
		if err := service.returnStrandedCharge(ctx, decided); err != nil {
			return true, err
		}
	}
	service.announce(ctx, decided, state.Status)
	return true, nil
}

func isDecided(status Status) bool {
	return status == StatusAuthorized || status == StatusSucceeded || status == StatusCanceled
}

func (service *PaymentService) RecheckRefunds(ctx context.Context) (int, error) {
	if service.refunds == nil {
		return 0, nil
	}
	sent, err := service.store.RefundsToCheck(ctx, recheckBatchSize)
	if err != nil {
		return 0, fmt.Errorf("list refunds to check: %w", err)
	}
	checked := 0
	var failures []error
	for _, refund := range sent {
		if err := service.recheckRefund(ctx, refund); err != nil {
			failures = append(failures, fmt.Errorf("check refund %s: %w", refund.ID, err))
			continue
		}
		checked++
	}
	return checked, errors.Join(failures...)
}

func (service *PaymentService) recheckRefund(ctx context.Context, sent SentRefund) error {
	if err := service.store.MarkRefundChecked(ctx, sent.ID); err != nil {
		return err
	}
	notice, exists, err := service.refunds.LookupRefund(ctx, sent.ID)
	if err != nil || !exists {
		return err
	}
	notice.IntentID, notice.Source = sent.IntentID, sent.Source
	_, err = service.store.RecordRefund(ctx, notice)
	return err
}

func reportUnmatched(ctx context.Context, event Event, status Status) {
	level := slog.LevelWarn
	if !event.TestMode && (status == StatusAuthorized || status == StatusSucceeded) {
		level = slog.LevelError
	}
	slog.Log(ctx, level, "Stripe event matches no recorded payment",
		"event_id", event.ID, "type", event.Type, "intent_id", event.IntentID, "booking_id", event.BookingID)
}

func (service *PaymentService) announce(ctx context.Context, event Event, status Status) {
	if status != StatusAuthorized && status != StatusSucceeded {
		return
	}
	if service.publisher == nil || event.BookingID == uuid.Nil {
		return
	}
	quote, err := service.store.QuoteBooking(ctx, event.GuestID, event.BookingID)
	if err != nil {
		slog.Warn("Announce payment change", "error", err, "booking_id", event.BookingID)
		return
	}
	if status == StatusAuthorized {
		service.publisher.Publish(quote.HostID, bookingEventKind, bookingEvent{BookingID: event.BookingID, Status: bookingRequested})
		return
	}
	changed := bookingEvent{BookingID: event.BookingID, Status: quote.BookingStatus}
	service.publisher.Publish(event.GuestID, bookingEventKind, changed)
	service.publisher.Publish(quote.HostID, bookingEventKind, changed)
}

func tooLateToPay(quote Quote, holdOnly bool, today time.Time) bool {
	if holdOnly {
		return quote.StartsOn.Before(today)
	}
	return quote.StartsOn.AddDate(0, 0, quote.Nights).Before(today)
}

func statusForEvent(eventType string) (Status, bool) {
	switch eventType {
	case EventAuthorized:
		return StatusAuthorized, true
	case EventSucceeded:
		return StatusSucceeded, true
	case EventFailed:
		return StatusFailed, true
	case EventCanceled:
		return StatusCanceled, true
	}
	return "", false
}
