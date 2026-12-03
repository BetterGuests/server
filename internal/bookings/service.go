package bookings

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/BetterGuests/BetterGuests-Server/internal/contactinfo"
	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/google/uuid"
)

var (
	ErrInvalidBooking        = errors.New("invalid booking")
	ErrBookingOverlaps       = errors.New("listing is already booked for part of that date range")
	ErrVerificationRequired  = errors.New("a current ID verification is required to book")
	ErrHostIDRequired        = errors.New("verify your ID again to approve bookings")
	ErrBookingNotFound       = errors.New("booking not found")
	ErrNotAwaitingApproval   = errors.New("booking is not awaiting approval")
	ErrDeclineReasonTooLong  = errors.New("a decline reason must be 500 characters or fewer")
	ErrDeclineReasonContact  = errors.New(contactinfo.Notice)
	ErrNotCancellable        = errors.New("booking can no longer be cancelled")
	ErrPaymentNotAuthorized  = errors.New("the guest has not put a card on hold for this booking")
	ErrCaptureFailed         = errors.New("the payment could not be completed")
	ErrHoldReleased          = errors.New("the card hold was released, most likely because the guest cancelled")
	ErrOwnListing            = errors.New("this is your own place, so block the dates instead of booking them")
	ErrStayAlreadyStarted    = errors.New("the check-in date has passed, so this booking can no longer be approved")
	ErrGuestBanned           = errors.New("this guest is suspended, so the booking cannot be approved")
	ErrReleaseFailed         = errors.New("we could not release the card, so the booking was not cancelled")
	ErrListingPaused         = errors.New("this listing is not taking bookings right now")
	ErrTripOverlaps          = errors.New("you already have a trip on these dates")
	ErrStayTooShort          = errors.New("this place needs a longer stay")
	ErrTooManyUnpaidRequests = errors.New("finish paying for your other booking requests, or let them expire, before making another")
	// ErrBookingRefused is deliberately vague: it covers an account linked to
	// a banned one, and says nothing about whose.
	ErrBookingRefused = errors.New("we couldn't approve this booking automatically; contact support and a person will review it")
)

// StepsRequiredError lists what a guest must still do before booking
// ("phone", "agreement", "id_check"), in order.
type StepsRequiredError struct{ Missing []string }

func (steps *StepsRequiredError) Error() string {
	return "finish verifying your account before booking: " + strings.Join(steps.Missing, ", ")
}

// Admission is the gate's answer for a booking it lets through.
type Admission struct {
	Level          string
	VerificationID *uuid.UUID
}

// LinkChecker reports a guest whose phone or card is on a banned account.
// At approval that refuses the booking without saying why (ErrBookingRefused).
type LinkChecker interface {
	LinkedToBan(ctx context.Context, accountID uuid.UUID) (bool, error)
}

// GuestGate decides, on the server, whether a guest may make this booking
// (progressive verification, internal/trust). Without one, the old rule
// applies: every guest needs a current ID check.
type GuestGate interface {
	Admit(ctx context.Context, guestID, listingID uuid.UUID, startsOn, endsOn time.Time) (Admission, error)
}

type VerificationChecker interface {
	CurrentVerificationID(ctx context.Context, accountID uuid.UUID) (uuid.UUID, bool, error)
}

const (
	minimumAnswerWindow = time.Hour
)

type PriceChangedError struct {
	TotalCents int
}

func (changed *PriceChangedError) Error() string {
	return "the price changed, check the new total"
}

type BookingService struct {
	store     BookingStore
	details   DetailStore
	verified  VerificationChecker
	gate      GuestGate
	links     LinkChecker
	publisher Publisher
	payments  PaymentHold
	bans      BanChecker
	discounts GuestDiscounts
	tiers     GuestTierResolver
	now       func() time.Time
	newID     func() uuid.UUID
}

func NewBookingService(store BookingStore) *BookingService {
	return &BookingService{store: store, now: time.Now, newID: uuid.New}
}

func (service *BookingService) WithVerification(checker VerificationChecker) *BookingService {
	service.verified = checker
	return service
}

// WithGate turns on progressive verification: the gate replaces the
// every-guest ID rule for new bookings.
func (service *BookingService) WithGate(gate GuestGate) *BookingService {
	service.gate = gate
	return service
}

// WithLinkCheck refuses approval for a guest linked to a banned account.
func (service *BookingService) WithLinkCheck(links LinkChecker) *BookingService {
	service.links = links
	return service
}

func (service *BookingService) WithBans(bans BanChecker) *BookingService {
	service.bans = bans
	return service
}

func (service *BookingService) WithDiscounts(discounts GuestDiscounts) *BookingService {
	service.discounts = discounts
	return service
}

func (service *BookingService) WithGuestTiers(tiers GuestTierResolver) *BookingService {
	service.tiers = tiers
	return service
}

func (service *BookingService) WithDetails(details DetailStore) *BookingService {
	service.details = details
	return service
}

func (service *BookingService) WithPayments(payments PaymentHold) *BookingService {
	service.payments = payments
	return service
}

func (service *BookingService) WithPublisher(publisher Publisher) *BookingService {
	service.publisher = publisher
	return service
}

type CreateBookingInput struct {
	ListingID uuid.UUID
	StartsOn  time.Time
	EndsOn    time.Time

	ExpectedTotalCents *int
}

func (service *BookingService) CreateBooking(
	ctx context.Context,
	guestID uuid.UUID,
	input CreateBookingInput,
) (Booking, error) {
	input, err := validateCreateInput(input)
	if err != nil {
		return Booking{}, err
	}
	if err := service.refuseAgainstListingRules(ctx, guestID, input); err != nil {
		return Booking{}, err
	}

	var verificationID *uuid.UUID
	level := ""
	switch {
	case service.gate != nil:
		admission, err := service.gate.Admit(ctx, guestID, input.ListingID, input.StartsOn, input.EndsOn)
		if err != nil {
			return Booking{}, err
		}
		verificationID, level = admission.VerificationID, admission.Level
	case service.verified != nil:
		id, current, err := service.verified.CurrentVerificationID(ctx, guestID)
		if err != nil {
			return Booking{}, fmt.Errorf("check verification: %w", err)
		}
		if !current {
			return Booking{}, ErrVerificationRequired
		}
		verificationID = &id
	}

	booking := Booking{
		VerificationID:    verificationID,
		VerificationLevel: level,
		ID:                service.newID(),
		ListingID:         input.ListingID,
		GuestID:           guestID,
		Status:            StatusRequested,
		StartsOn:          input.StartsOn,
		EndsOn:            input.EndsOn,
		CreatedAt:         service.now().UTC(),

		ExpectedTotalCents: input.ExpectedTotalCents,
	}

	if service.discounts != nil {
		percent, err := service.discounts.PercentFor(ctx, guestID, input.ListingID)
		if err != nil {
			return Booking{}, fmt.Errorf("work out guest discount: %w", err)
		}
		booking.DiscountPercent = percent
	}

	if err := service.clearAbandonedCheckouts(ctx, guestID, input); err != nil {
		return Booking{}, err
	}

	if err := service.store.Create(ctx, guestID.String(), booking); err != nil {
		return Booking{}, err
	}
	return booking, nil
}

func (overlap *TripOverlapError) Error() string {
	return ErrTripOverlaps.Error()
}

func (overlap *TripOverlapError) Unwrap() error {
	return ErrTripOverlaps
}

func (service *BookingService) requireHostID(ctx context.Context, hostID uuid.UUID) error {
	if service.verified == nil {
		return nil
	}
	_, current, err := service.verified.CurrentVerificationID(ctx, hostID)
	if err != nil {
		return fmt.Errorf("check host verification: %w", err)
	}
	if !current {
		return ErrHostIDRequired
	}
	return nil
}

func (service *BookingService) clearAbandonedCheckouts(ctx context.Context, guestID uuid.UUID, input CreateBookingInput) error {
	if service.details == nil {
		return nil
	}
	others, err := service.details.ListOverlapping(ctx, guestID, input.StartsOn, input.EndsOn)
	if err != nil {
		return fmt.Errorf("find overlapping trips: %w", err)
	}
	for _, other := range others {
		if !abandonedCheckout(other) {
			return &TripOverlapError{Trip: other}
		}
	}
	for _, other := range others {
		if _, err := service.Cancel(ctx, guestID, other.ID); err != nil {
			return fmt.Errorf("cancel abandoned checkout: %w", err)
		}
	}
	return nil
}

func abandonedCheckout(detail Detail) bool {
	return detail.Status == StatusRequested &&
		detail.PaymentStatus != paymentAuthorized &&
		detail.PaymentStatus != paymentSucceeded
}

func (service *BookingService) Get(ctx context.Context, actorID, bookingID uuid.UUID) (Detail, error) {
	detail, err := service.details.Get(ctx, actorID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	return service.withGuestTier(ctx, detail), nil
}

func (service *BookingService) ListForGuest(ctx context.Context, guestID uuid.UUID) ([]Detail, error) {
	return service.details.ListForGuest(ctx, guestID)
}

func (service *BookingService) ListForHost(ctx context.Context, hostID uuid.UUID) ([]Detail, error) {
	details, err := service.details.ListForHost(ctx, hostID)
	if err != nil {
		return nil, err
	}
	return service.withGuestTiers(ctx, details), nil
}

func (service *BookingService) ListRequestsForHost(ctx context.Context, hostID uuid.UUID) ([]Detail, error) {
	details, err := service.details.ListRequestsForHost(ctx, hostID)
	if err != nil {
		return nil, err
	}
	return service.withGuestTiers(ctx, details), nil
}

func (service *BookingService) withGuestTier(ctx context.Context, detail Detail) Detail {
	if service.tiers == nil || detail.Role != RoleHost {
		return detail
	}
	return service.withGuestTiers(ctx, []Detail{detail})[0]
}

func (service *BookingService) withGuestTiers(ctx context.Context, details []Detail) []Detail {
	if service.tiers == nil {
		return details
	}
	resolved := make(map[uuid.UUID]string, len(details))
	for index, detail := range details {
		if detail.Role != RoleHost {
			continue
		}
		tier, known := resolved[detail.GuestID]
		if !known {
			result, err := service.tiers.TierOf(ctx, detail.GuestID)
			if err != nil {
				slog.Warn("Guest tier unavailable", "booking_id", detail.ID, "error", err)
				continue
			}
			tier = string(result)
			resolved[detail.GuestID] = tier
		}
		details[index].GuestTier = tier
	}
	return details
}

func (service *BookingService) Approve(ctx context.Context, hostID, bookingID uuid.UUID) (Detail, error) {
	detail, err := service.details.Get(ctx, hostID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	if detail.Role != RoleHost {
		return Detail{}, ErrBookingNotFound
	}
	if service.payments != nil && detail.PaymentStatus != paymentAuthorized {
		if detail.Status == StatusPending && detail.PaymentStatus == paymentSucceeded {
			return detail, nil
		}
		return Detail{}, ErrPaymentNotAuthorized
	}
	if detail.ListingPaused {
		return Detail{}, ErrListingPaused
	}
	earliestApprovable, err := stays.DateIn(service.now().Add(-minimumAnswerWindow), detail.ListingTimeZone)
	if err != nil {
		return Detail{}, err
	}
	if detail.StartsOn.Before(earliestApprovable) {
		return Detail{}, ErrStayAlreadyStarted
	}
	if err := service.requireHostID(ctx, hostID); err != nil {
		return Detail{}, err
	}
	if err := service.refuseBannedGuest(ctx, detail.GuestID); err != nil {
		return Detail{}, err
	}
	if service.links != nil {
		linked, err := service.links.LinkedToBan(ctx, detail.GuestID)
		if err != nil {
			return Detail{}, fmt.Errorf("check guest links: %w", err)
		}
		if linked {
			return Detail{}, ErrBookingRefused
		}
	}
	switch detail.Status {
	case StatusRequested:
		if err := service.details.Decide(ctx, hostID, bookingID, StatusPending, "", service.now().UTC()); err != nil {
			return Detail{}, err
		}
	case StatusPending:
	default:
		return Detail{}, ErrNotAwaitingApproval
	}
	if service.payments != nil {
		if err := service.payments.Capture(ctx, hostID, bookingID); err != nil {
			if service.holdReleased(ctx, hostID, bookingID) {
				return Detail{}, ErrHoldReleased
			}
			slog.Error("Capture held payment", "error", err)
			return Detail{}, ErrCaptureFailed
		}
	}
	return service.finish(ctx, hostID, bookingID, detail.GuestID)
}

type releaseChecker interface {
	Released(ctx context.Context, actorID, bookingID uuid.UUID) (bool, error)
}

func (service *BookingService) holdReleased(ctx context.Context, hostID, bookingID uuid.UUID) bool {
	checker, ok := service.payments.(releaseChecker)
	if !ok {
		return false
	}
	released, err := checker.Released(ctx, hostID, bookingID)
	if err != nil {
		slog.Warn("Check whether the card hold was released", "error", err, "booking_id", bookingID)
		return false
	}
	return released
}

func (service *BookingService) refuseBannedGuest(ctx context.Context, guestID uuid.UUID) error {
	if service.bans == nil {
		return nil
	}
	banned, err := service.bans.IsBanned(ctx, guestID)
	if err != nil {
		return fmt.Errorf("check guest ban: %w", err)
	}
	if banned {
		return ErrGuestBanned
	}
	return nil
}

func (service *BookingService) Decline(ctx context.Context, hostID, bookingID uuid.UUID, reason string) (Detail, error) {
	reason = strings.TrimSpace(reason)
	if utf8.RuneCountInString(reason) > MaxDeclineReasonLength {
		return Detail{}, ErrDeclineReasonTooLong
	}
	if contactinfo.Found(reason) {
		return Detail{}, ErrDeclineReasonContact
	}
	if err := service.details.Decide(ctx, hostID, bookingID, StatusDeclined, reason, service.now().UTC()); err != nil {
		return Detail{}, err
	}
	service.release(ctx, hostID, bookingID)
	detail, err := service.details.Get(ctx, hostID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	service.publish(detail.GuestID, detail)
	return detail, nil
}

func (service *BookingService) Cancel(ctx context.Context, guestID, bookingID uuid.UUID) (Detail, error) {
	current, err := service.details.Get(ctx, guestID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	if current.GuestID != guestID {
		return Detail{}, ErrBookingNotFound
	}
	if !cancellable(current) {
		return Detail{}, ErrNotCancellable
	}
	if service.payments != nil {
		if err := service.payments.Release(ctx, guestID, bookingID); err != nil {
			slog.Error("Release held payment", "error", err, "booking_id", bookingID)
			return Detail{}, ErrReleaseFailed
		}
	}
	if err := service.details.CancelByGuest(ctx, guestID, bookingID); err != nil {
		return Detail{}, err
	}
	detail, err := service.details.Get(ctx, guestID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	service.publish(detail.HostID, detail)
	return detail, nil
}

func cancellable(detail Detail) bool {
	open := detail.Status == StatusRequested || detail.Status == StatusPending
	return open && detail.PaymentStatus != paymentSucceeded
}

func (service *BookingService) finish(ctx context.Context, actorID, bookingID, notify uuid.UUID) (Detail, error) {
	detail, err := service.details.Get(ctx, actorID, bookingID)
	if err != nil {
		return Detail{}, err
	}
	service.publish(notify, detail)
	return service.withGuestTier(ctx, detail), nil
}

func (service *BookingService) release(ctx context.Context, actorID, bookingID uuid.UUID) {
	if service.payments == nil {
		return
	}
	if err := service.payments.Release(ctx, actorID, bookingID); err != nil {
		slog.Error("Release held payment", "error", err, "booking_id", bookingID)
	}
}

func (service *BookingService) publish(userID uuid.UUID, detail Detail) {
	if service.publisher == nil {
		return
	}
	service.publisher.Publish(userID, BookingEventKind, BookingEvent{BookingID: detail.ID, Status: detail.Status})
}

func validateCreateInput(input CreateBookingInput) (CreateBookingInput, error) {
	if input.ListingID == uuid.Nil {
		return input, fmt.Errorf("%w: listing_id is required", ErrInvalidBooking)
	}

	input.StartsOn = truncateToDate(input.StartsOn)
	input.EndsOn = truncateToDate(input.EndsOn)

	if !input.EndsOn.After(input.StartsOn) {
		return input, fmt.Errorf("%w: ends_on must be after starts_on", ErrInvalidBooking)
	}
	if input.EndsOn.Sub(input.StartsOn) > stays.MaxNights*24*time.Hour {
		return input, fmt.Errorf("%w: a booking cannot exceed %d nights", ErrInvalidBooking, stays.MaxNights)
	}
	return input, nil
}

func (service *BookingService) refuseAgainstListingRules(ctx context.Context, guestID uuid.UUID, input CreateBookingInput) error {
	rules, err := service.store.ListingRules(ctx, guestID.String(), input.ListingID, input.StartsOn)
	if err != nil {
		return err
	}
	today, err := stays.DateIn(service.now(), rules.TimeZone)
	if err != nil {
		return err
	}
	if input.StartsOn.Before(today) {
		return fmt.Errorf("%w: starts_on cannot be in the past", ErrInvalidBooking)
	}
	if input.StartsOn.After(today.AddDate(0, 0, MaxDaysAhead)) {
		return fmt.Errorf("%w: starts_on cannot be more than %d days ahead", ErrInvalidBooking, MaxDaysAhead)
	}
	if rules.UnpaidRequests >= MaxUnpaidRequests {
		return ErrTooManyUnpaidRequests
	}
	if nights := int(input.EndsOn.Sub(input.StartsOn) / (24 * time.Hour)); nights < rules.MinimumNights {
		return fmt.Errorf("%w: at least %d nights", ErrStayTooShort, rules.MinimumNights)
	}
	return nil
}

func truncateToDate(value time.Time) time.Time {
	return time.Date(value.Year(), value.Month(), value.Day(), 0, 0, 0, 0, time.UTC)
}
