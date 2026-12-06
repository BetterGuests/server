package cancellations

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/google/uuid"
)

var (
	ErrBookingNotFound = errors.New("booking not found")
	ErrNotCancellable  = errors.New("this booking can no longer be cancelled here")
	ErrReportClosed    = errors.New("problems can be reported from check-in until 24 hours after")
	ErrAlreadyReported = errors.New("you already reported a problem with this stay")
	ErrInvalidReport   = errors.New("invalid report")
	ErrNotAdmin        = errors.New("not found")
	ErrAlreadyDecided  = errors.New("this report was already decided")
	ErrPartyToReport   = errors.New("you are the guest or host on this stay, so another admin has to decide it")
	ErrStayUnderway    = errors.New("this stay has already started, so it cannot be cancelled here")
	ErrHostBanned      = errors.New("this host is banned; lift the ban to reopen the listing")
	ErrListingNotFound = errors.New("listing not found")
	ErrAlreadyPaused   = errors.New("this listing is already paused")
	ErrNotPaused       = errors.New("this listing is not paused")
	ErrInvalidReason   = errors.New("give a reason of 1-200 characters")
)

const cancelTimeout = time.Minute

type CancellationService struct {
	store     Store
	publisher Publisher
	photos    PhotoSigner
	hostFees  HostFeeReverser
	now       func() time.Time
}

func NewCancellationService(store Store, publisher Publisher) *CancellationService {
	return &CancellationService{store: store, publisher: publisher, now: time.Now}
}

type HostFeeReverser interface {
	Reverse(ctx context.Context, hostID, bookingID uuid.UUID) error
}

func (service *CancellationService) WithHostFees(fees HostFeeReverser) *CancellationService {
	service.hostFees = fees
	return service
}

func (service *CancellationService) reverseHostFee(ctx context.Context, hostID, bookingID uuid.UUID) {
	if service.hostFees == nil {
		return
	}
	if err := service.hostFees.Reverse(ctx, hostID, bookingID); err != nil {
		slog.Error("Reverse host fee", "error", err, "booking_id", bookingID)
	}
}

func (service *CancellationService) WithListingPhotos(photos PhotoSigner) *CancellationService {
	service.photos = photos
	return service
}

func (service *CancellationService) Options(ctx context.Context, actorID, bookingID uuid.UUID) (Options, error) {
	booking, err := service.store.Booking(ctx, actorID, bookingID)
	if err != nil {
		return Options{}, err
	}
	return optionsFor(booking, actorID, service.now().UTC())
}

func (service *CancellationService) Cancel(ctx context.Context, actorID, bookingID uuid.UUID) (Options, error) {
	booking, err := service.store.Booking(ctx, actorID, bookingID)
	if err != nil {
		return Options{}, err
	}
	now := service.now().UTC()
	options, err := optionsFor(booking, actorID, now)
	if err != nil {
		return Options{}, err
	}
	if !options.CanCancel {
		return Options{}, ErrNotCancellable
	}
	cancellation := Cancellation{
		BookingID:   booking.BookingID,
		GuestID:     booking.GuestID,
		HostID:      booking.HostID,
		ListingID:   booking.ListingID,
		CancelledBy: ByGuest,
	}
	other := booking.HostID
	if options.Role == RoleHost {
		cancellation.CancelledBy = ByHost
		other = booking.GuestID
	}
	// The cancellation and its fee refund finish together.
	ctx, cancel := context.WithTimeout(context.WithoutCancel(ctx), cancelTimeout)
	defer cancel()
	if err := service.store.Cancel(ctx, actorID, cancellation, now.Add(-HostCancellationPeriod)); err != nil {
		return Options{}, err
	}
	service.reverseHostFee(ctx, booking.HostID, booking.BookingID)
	service.publisher.Publish(other, bookingEventKind, BookingEvent{BookingID: bookingID, Status: statusCancelled})
	return service.Options(ctx, actorID, bookingID)
}

func (service *CancellationService) Report(ctx context.Context, guestID, bookingID uuid.UUID, details string) (Options, error) {
	details = strings.TrimSpace(details)
	length := utf8.RuneCountInString(details)
	if length == 0 || length > maxReportRunes || !utf8.ValidString(details) {
		return Options{}, fmt.Errorf("%w: describe the problem in 1-%d characters", ErrInvalidReport, maxReportRunes)
	}
	booking, err := service.store.Booking(ctx, guestID, bookingID)
	if err != nil {
		return Options{}, err
	}
	options, err := optionsFor(booking, guestID, service.now().UTC())
	if err != nil {
		return Options{}, err
	}
	if booking.Report != nil {
		return Options{}, ErrAlreadyReported
	}
	if !options.CanReport {
		return Options{}, ErrReportClosed
	}
	err = service.store.CreateReport(ctx, Report{
		BookingID: bookingID, GuestID: guestID, HostID: booking.HostID, ListingTitle: booking.ListingTitle,
		Details: details,
	})
	if err != nil {
		return Options{}, err
	}
	service.publisher.Publish(booking.HostID, bookingEventKind, BookingEvent{BookingID: bookingID, Status: booking.Status})
	return service.Options(ctx, guestID, bookingID)
}

func (service *CancellationService) Reports(ctx context.Context, adminID uuid.UUID, status ReportStatus) ([]TeamReport, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	return service.store.TeamReports(ctx, adminID, status, maxListedReports)
}

func (service *CancellationService) TeamCancel(ctx context.Context, adminID, bookingID uuid.UUID) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	booking, err := service.store.SuspendedBooking(ctx, adminID, bookingID)
	if err != nil {
		return err
	}
	if booking.Status == statusConfirmed {
		checkInAt, err := stays.Moment(booking.StartsOn, booking.CheckInTime, booking.TimeZone)
		if err != nil {
			return err
		}
		if !service.now().UTC().Before(checkInAt) {
			return ErrStayUnderway
		}
	}
	cancellation := Cancellation{
		BookingID:   booking.BookingID,
		GuestID:     booking.GuestID,
		HostID:      booking.HostID,
		ListingID:   booking.ListingID,
		CancelledBy: ByTeam,
	}
	if err := service.store.TeamCancel(ctx, adminID, cancellation, booking.Status); err != nil {
		return err
	}
	slog.Info("Booking cancelled by the team", "booking_id", bookingID, "admin_id", adminID)
	service.reverseHostFee(ctx, booking.HostID, booking.BookingID)
	for _, account := range []uuid.UUID{booking.GuestID, booking.HostID} {
		service.publisher.Publish(account, bookingEventKind, BookingEvent{BookingID: bookingID, Status: statusCancelled})
	}
	return nil
}

func (service *CancellationService) Resolve(ctx context.Context, adminID, bookingID uuid.UUID, decision Decision) (Report, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return Report{}, err
	}
	decision.Note = strings.TrimSpace(decision.Note)
	if utf8.RuneCountInString(decision.Note) > maxNoteRunes {
		return Report{}, fmt.Errorf("%w: check the note", ErrInvalidReport)
	}
	report, err := service.store.Resolve(ctx, adminID, bookingID, decision, service.now().UTC())
	if err != nil {
		return Report{}, err
	}
	service.publisher.Publish(report.GuestID, bookingEventKind, BookingEvent{BookingID: bookingID, Status: string(report.Status)})
	return report, nil
}

func (service *CancellationService) AdminListings(ctx context.Context, adminID uuid.UUID) ([]AdminListing, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	since := service.now().UTC().Add(-HostCancellationPeriod)
	listings, err := service.store.AdminListings(ctx, adminID, since, maxListedListings)
	if err != nil {
		return nil, err
	}
	for index := range listings {
		listings[index].CoverPhotoURL = service.signedCoverPhoto(ctx, listings[index].ListingID, listings[index].CoverPhotoKey)
	}
	return listings, nil
}

func (service *CancellationService) PopularListings(ctx context.Context, adminID uuid.UUID, cities []string) ([]PopularListing, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	since := service.now().UTC().Add(-PopularityPeriod)
	listings, err := service.store.PopularListings(ctx, adminID, since, PopularCities(cities), maxPopularListings)
	if err != nil {
		return nil, err
	}
	for index := range listings {
		listings[index].CoverPhotoURL = service.signedCoverPhoto(ctx, listings[index].ListingID, listings[index].CoverPhotoKey)
	}
	return listings, nil
}

func PopularCities(cities []string) []string {
	picked := []string{}
	seen := map[string]bool{}
	for _, city := range cities {
		name := strings.ToLower(strings.TrimSpace(city))
		if name == "" || seen[name] || utf8.RuneCountInString(name) > maxPopularCityRunes {
			continue
		}
		seen[name] = true
		picked = append(picked, name)
		if len(picked) == maxPopularCities {
			break
		}
	}
	return picked
}

func (service *CancellationService) signedCoverPhoto(ctx context.Context, listingID uuid.UUID, key string) string {
	if service.photos == nil || key == "" {
		return ""
	}
	url, err := service.photos.PresignDownload(ctx, key, coverPhotoURLLifetime)
	if err != nil {
		slog.Error("presign listing cover photo", "listing_id", listingID, "error", err)
		return ""
	}
	return url
}

func (service *CancellationService) PauseListing(ctx context.Context, adminID, listingID uuid.UUID, reason string) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	reason = strings.TrimSpace(reason)
	if length := utf8.RuneCountInString(reason); length == 0 || length > maxPauseReasonRunes || !utf8.ValidString(reason) {
		return ErrInvalidReason
	}
	hostID, err := service.store.PauseListing(ctx, adminID, listingID, reason)
	if err != nil {
		return err
	}
	slog.Info("Listing paused by the team", "listing_id", listingID, "admin_id", adminID)
	service.publisher.Publish(hostID, listingEventKind, ListingEvent{ListingID: listingID, Paused: true})
	return nil
}

func (service *CancellationService) UnpauseListing(ctx context.Context, adminID, listingID uuid.UUID) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	hostID, err := service.store.UnpauseListing(ctx, adminID, listingID, service.now().UTC())
	if err != nil {
		return err
	}
	slog.Info("Listing pause lifted", "listing_id", listingID, "admin_id", adminID)
	service.publisher.Publish(hostID, listingEventKind, ListingEvent{ListingID: listingID, Paused: false})
	return nil
}

func (service *CancellationService) ExpireRequests(ctx context.Context) (int, error) {
	requests, err := service.store.ExpiredRequests(ctx, jobBatchSize)
	if err != nil {
		return 0, fmt.Errorf("list expired requests: %w", err)
	}
	expired := 0
	var failures []error
	for _, request := range requests {
		if err := service.store.Expire(ctx, request); err != nil {
			if !errors.Is(err, ErrNotCancellable) {
				failures = append(failures, fmt.Errorf("expire booking %s: %w", request.BookingID, err))
			}
			continue
		}
		expired++
	}
	return expired, errors.Join(failures...)
}

func (service *CancellationService) requireAdmin(ctx context.Context, accountID uuid.UUID) error {
	admin, err := service.store.IsAdmin(ctx, accountID)
	if err != nil {
		return err
	}
	if !admin {
		return ErrNotAdmin
	}
	return nil
}

func optionsFor(booking Booking, actorID uuid.UUID, now time.Time) (Options, error) {
	checkInAt, err := stays.Moment(booking.StartsOn, booking.CheckInTime, booking.TimeZone)
	if err != nil {
		return Options{}, err
	}
	options := Options{
		BookingID:    booking.BookingID,
		Role:         RoleGuest,
		Cancellation: booking.Cancellation,
		Report:       booking.Report,
	}
	if booking.HostID == actorID {
		options.Role = RoleHost
	}
	if booking.Status == statusConfirmed && now.Before(checkInAt) {
		options.CanCancel = true
	}
	closes := checkInAt.Add(ReportWindow)
	underway := booking.Status == statusConfirmed || booking.Status == statusCompleted
	if options.Role == RoleGuest && underway && booking.Report == nil && !now.Before(checkInAt) && now.Before(closes) {
		options.CanReport = true
		options.ReportClosesAt = &closes
	}
	return options, nil
}
