package trust

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/google/uuid"
)

// Store is the persistence the service needs (PostgresStore in production).
type Store interface {
	Account(ctx context.Context, accountID uuid.UUID) (AccountFacts, error)
	Listing(ctx context.Context, accountID, listingID uuid.UUID) (ListingFacts, error)
	StayCents(ctx context.Context, accountID, listingID uuid.UUID, startsOn, endsOn time.Time) (int, error)
	AddIdentifier(ctx context.Context, accountID uuid.UUID, kind string, hash []byte) error
	RemovePhone(ctx context.Context, accountID uuid.UUID) error
	AcceptAgreement(ctx context.Context, accountID uuid.UUID, version string) error
	SetListingRequirement(ctx context.Context, hostID, listingID uuid.UUID, required bool) error
	ListingRequirement(ctx context.Context, hostID, listingID uuid.UUID) (bool, error)
	SetTeamRequirement(ctx context.Context, adminID, accountID uuid.UUID, required bool, reason string) error
	SetLinkClearance(ctx context.Context, adminID, accountID uuid.UUID, cleared bool, reason string) error
}

// PhoneSource reads the account's verified mobile number from the sign-in
// provider (Clerk). An empty string means no verified number.
type PhoneSource interface {
	VerifiedPhone(ctx context.Context, accountID uuid.UUID) (string, error)
}

// VerificationChecker reports a current, unrevoked ID check (the in-house
// check or an older Persona one), as bookings already uses.
type VerificationChecker interface {
	CurrentVerificationID(ctx context.Context, accountID uuid.UUID) (uuid.UUID, bool, error)
}

var (
	ErrAgreementOutdated = errors.New("the guest agreement changed; read it again")
	ErrNoVerifiedPhone   = errors.New("verify a mobile number first")
	ErrReasonRequired    = errors.New("give a reason (up to 300 characters)")
	ErrBadDates          = errors.New("choose check-in and check-out dates")
)

type Service struct {
	store    Store
	phones   PhoneSource
	verified VerificationChecker
	hasher   Hasher
	limits   Thresholds
	now      func() time.Time
}

func NewService(store Store, phones PhoneSource, verified VerificationChecker, hasher Hasher) *Service {
	return &Service{store: store, phones: phones, verified: verified, hasher: hasher, limits: DefaultThresholds, now: time.Now}
}

// Status is what the guest sees about their own basics.
type Status struct {
	PhoneVerified           bool   `json:"phone_verified"`
	AgreementAccepted       bool   `json:"agreement_accepted"`
	CurrentAgreementVersion string `json:"current_agreement_version"`
	IDVerified              bool   `json:"id_verified"`
	CompletedStays          int    `json:"completed_stays"`
	TeamRequiresID          bool   `json:"team_requires_id"`
}

func (service *Service) Status(ctx context.Context, accountID uuid.UUID) (Status, error) {
	facts, err := service.store.Account(ctx, accountID)
	if err != nil {
		return Status{}, err
	}
	idVerified, err := service.idVerified(ctx, accountID)
	if err != nil {
		return Status{}, err
	}
	return Status{
		PhoneVerified: facts.PhoneVerified, AgreementAccepted: facts.AgreementVersion == AgreementVersion,
		CurrentAgreementVersion: AgreementVersion, IDVerified: idVerified,
		CompletedStays: facts.CompletedStays, TeamRequiresID: facts.TeamRequiresID,
	}, nil
}

func (service *Service) idVerified(ctx context.Context, accountID uuid.UUID) (bool, error) {
	verification, err := service.currentVerification(ctx, accountID)
	return verification != nil, err
}

// currentVerification returns the account's current ID check, or nil.
func (service *Service) currentVerification(ctx context.Context, accountID uuid.UUID) (*uuid.UUID, error) {
	if service.verified == nil {
		return nil, nil
	}
	id, current, err := service.verified.CurrentVerificationID(ctx, accountID)
	if err != nil {
		return nil, fmt.Errorf("check ID verification: %w", err)
	}
	if !current {
		return nil, nil
	}
	return &id, nil
}

// SyncPhone reads the verified number from Clerk, never from the request,
// and stores only its keyed hash. A number removed in Clerk is forgotten.
func (service *Service) SyncPhone(ctx context.Context, accountID uuid.UUID) (Status, error) {
	number, err := service.phones.VerifiedPhone(ctx, accountID)
	if err != nil {
		return Status{}, fmt.Errorf("read verified phone: %w", err)
	}
	if number == "" {
		if err := service.store.RemovePhone(ctx, accountID); err != nil {
			return Status{}, err
		}
		return Status{}, ErrNoVerifiedPhone
	}
	hash, err := service.hasher.Phone(number)
	if err != nil {
		if removeErr := service.store.RemovePhone(ctx, accountID); removeErr != nil {
			return Status{}, removeErr
		}
		return Status{}, ErrNoVerifiedPhone
	}
	if err := service.store.AddIdentifier(ctx, accountID, "phone", hash); err != nil {
		return Status{}, err
	}
	return service.Status(ctx, accountID)
}

// AcceptAgreement records that the guest accepted the current agreement.
// The website must send the version it showed, so an outdated page can't
// accept text the guest never saw.
func (service *Service) AcceptAgreement(ctx context.Context, accountID uuid.UUID, version string) (Status, error) {
	if version != AgreementVersion {
		return Status{}, ErrAgreementOutdated
	}
	if err := service.store.AcceptAgreement(ctx, accountID, version); err != nil {
		return Status{}, err
	}
	return service.Status(ctx, accountID)
}

// RecordCard stores a keyed hash of a card's Stripe fingerprint after a
// card hold succeeds. Failures are logged, not returned: the hold itself
// already happened.
func (service *Service) RecordCard(ctx context.Context, accountID uuid.UUID, fingerprint string) {
	hash, err := service.hasher.Card(fingerprint)
	if err != nil {
		return
	}
	if err := service.store.AddIdentifier(ctx, accountID, "card", hash); err != nil {
		slog.Warn("Could not record a card for ban matching", "error", err)
	}
}

// Requirements says what a guest needs for a booking request. Missing
// steps are listed; nothing is decided by the website.
func (service *Service) Requirements(ctx context.Context, guestID, listingID uuid.UUID, startsOn, endsOn time.Time) (Decision, error) {
	decision, _, err := service.evaluate(ctx, guestID, listingID, startsOn, endsOn)
	return decision, err
}

// evaluate returns the decision and the verification it relied on, read
// once, so the gate never admits an ID-check booking without one.
func (service *Service) evaluate(ctx context.Context, guestID, listingID uuid.UUID, startsOn, endsOn time.Time) (Decision, *uuid.UUID, error) {
	if !endsOn.After(startsOn) {
		return Decision{}, nil, ErrBadDates
	}
	account, err := service.store.Account(ctx, guestID)
	if err != nil {
		return Decision{}, nil, err
	}
	listing, err := service.store.Listing(ctx, guestID, listingID)
	if err != nil {
		return Decision{}, nil, err
	}
	verification, err := service.currentVerification(ctx, guestID)
	if err != nil {
		return Decision{}, nil, err
	}
	stayCents, err := service.store.StayCents(ctx, guestID, listingID, startsOn, endsOn)
	if err != nil {
		return Decision{}, nil, err
	}
	nights := daysBetween(startsOn, endsOn)
	facts := Facts{
		PhoneVerified: account.PhoneVerified, AgreementCurrent: account.AgreementVersion == AgreementVersion,
		IDVerified: verification != nil, CompletedStays: account.CompletedStays, TeamRequiresID: account.TeamRequiresID,
		SharedIdentifier: account.SharedIdentifier, LinkedToBan: account.LinkedToBan,
		HostRequiresID: listing.RequiresID, Nights: nights,
		// The guest pays exactly this: the nights, priced night by night as
		// the booking will lock them, plus the cleaning fee. The host pays
		// the platform fee; there are no guest fees or taxes.
		TotalCents:     stayCents + listing.CleaningFeeCents,
		DaysUntilStart: daysBetween(today(service.now(), listing.TimeZone), startsOn),
	}
	return Evaluate(facts, service.limits), verification, nil
}

// Admit is the booking gate (bookings.GuestGate). It refuses a booking that
// is linked to a banned account or is missing a step, and otherwise reports
// the level and, for the ID check, the verification it relies on.
func (service *Service) Admit(ctx context.Context, guestID, listingID uuid.UUID, startsOn, endsOn time.Time) (bookings.Admission, error) {
	decision, verification, err := service.evaluate(ctx, guestID, listingID, startsOn, endsOn)
	if errors.Is(err, ErrListingNotFound) {
		return bookings.Admission{}, bookings.ErrInvalidBooking
	}
	if err != nil {
		return bookings.Admission{}, err
	}
	if decision.Blocked {
		return bookings.Admission{}, bookings.ErrBookingRefused
	}
	missing := make([]string, 0, len(decision.Missing))
	for _, step := range decision.Missing {
		missing = append(missing, string(step))
	}
	if len(missing) > 0 {
		return bookings.Admission{}, &bookings.StepsRequiredError{Missing: missing}
	}
	admission := bookings.Admission{Level: string(decision.Level), VerificationID: verification}
	if decision.Level == LevelIDCheck && verification == nil {
		return bookings.Admission{}, &bookings.StepsRequiredError{Missing: []string{string(StepIDCheck)}}
	}
	return admission, nil
}

// LinkedToBan reports whether the account's phone or card is on a banned
// account (bookings.LinkChecker, used at approval).
func (service *Service) LinkedToBan(ctx context.Context, accountID uuid.UUID) (bool, error) {
	facts, err := service.store.Account(ctx, accountID)
	if err != nil {
		return false, err
	}
	return facts.LinkedToBan, nil
}

func (service *Service) SetListingRequirement(ctx context.Context, hostID, listingID uuid.UUID, required bool) error {
	return service.store.SetListingRequirement(ctx, hostID, listingID, required)
}

func (service *Service) ListingRequirement(ctx context.Context, hostID, listingID uuid.UUID) (bool, error) {
	return service.store.ListingRequirement(ctx, hostID, listingID)
}

func (service *Service) SetTeamRequirement(ctx context.Context, adminID, accountID uuid.UUID, required bool, reason string) error {
	if required && (len(reason) == 0 || len(reason) > 300) {
		return ErrReasonRequired
	}
	return service.store.SetTeamRequirement(ctx, adminID, accountID, required, reason)
}

// SetLinkClearance records a person's review of a refused account: a
// cleared account's phone and card matches no longer refuse it or trigger
// the ID check. A reason is required to clear.
func (service *Service) SetLinkClearance(ctx context.Context, adminID, accountID uuid.UUID, cleared bool, reason string) error {
	if cleared && (len(reason) == 0 || len(reason) > 300) {
		return ErrReasonRequired
	}
	return service.store.SetLinkClearance(ctx, adminID, accountID, cleared, reason)
}
