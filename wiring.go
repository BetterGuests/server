package main

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/agentoauth"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
	"github.com/BetterGuests/BetterGuests-Server/internal/automessages"
	"github.com/BetterGuests/BetterGuests-Server/internal/availability"
	"github.com/BetterGuests/BetterGuests-Server/internal/bans"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/boosts"
	"github.com/BetterGuests/BetterGuests-Server/internal/calendars"
	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/compliance"
	"github.com/BetterGuests/BetterGuests-Server/internal/destinations"
	"github.com/BetterGuests/BetterGuests-Server/internal/email"
	"github.com/BetterGuests/BetterGuests-Server/internal/feedback"
	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/BetterGuests/BetterGuests-Server/internal/hostdiscounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/identityproxy"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/messages"
	"github.com/BetterGuests/BetterGuests-Server/internal/monitoring"
	"github.com/BetterGuests/BetterGuests-Server/internal/nearby"
	"github.com/BetterGuests/BetterGuests-Server/internal/notifications"
	"github.com/BetterGuests/BetterGuests-Server/internal/objectstore"
	"github.com/BetterGuests/BetterGuests-Server/internal/pms"
	"github.com/BetterGuests/BetterGuests-Server/internal/pricing"
	"github.com/BetterGuests/BetterGuests-Server/internal/profiles"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofs"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofscan"
	"github.com/BetterGuests/BetterGuests-Server/internal/publicweb"
	"github.com/BetterGuests/BetterGuests-Server/internal/realtime"
	"github.com/BetterGuests/BetterGuests-Server/internal/reports"
	"github.com/BetterGuests/BetterGuests-Server/internal/reviewdigest"
	"github.com/BetterGuests/BetterGuests-Server/internal/reviews"
	"github.com/BetterGuests/BetterGuests-Server/internal/screening"
	"github.com/BetterGuests/BetterGuests-Server/internal/searchassist"
	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/BetterGuests/BetterGuests-Server/internal/teamevents"
	"github.com/BetterGuests/BetterGuests-Server/internal/testskip"
	"github.com/BetterGuests/BetterGuests-Server/internal/timezones"
	"github.com/BetterGuests/BetterGuests-Server/internal/trust"
	"github.com/BetterGuests/BetterGuests-Server/internal/usermap"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/BetterGuests/BetterGuests-Server/internal/waitlist"
	"github.com/BetterGuests/BetterGuests-Server/internal/wishlists"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	photoDownloadDeadline = 30 * time.Second
	calendarFetchDeadline = 10 * time.Second
)

func buildRouteDeps(pool *pgxpool.Pool) (routeDeps, error) {
	origins, err := allowedOrigins()
	if err != nil {
		return routeDeps{}, fmt.Errorf("CORS configuration: %w", err)
	}

	clerkConfig, err := auth.ConfigFromEnv()
	if err != nil {
		return routeDeps{}, fmt.Errorf("clerk configuration: %w", err)
	}
	clerkVerifier, err := auth.NewClerkTokenVerifier(clerkConfig)
	if err != nil {
		return routeDeps{}, fmt.Errorf("clerk configuration: %w", err)
	}
	accountStore := accounts.NewPostgresAccountStore(pool)
	accountService := accounts.NewAccountService(accountStore)
	nameFetcher, err := auth.NewClerkNameFetcher(clerkConfig)
	if err != nil {
		return routeDeps{}, fmt.Errorf("clerk configuration: %w", err)
	}
	banStore := bans.NewPostgresBanStore(pool)
	deletionStore := accountdeletion.NewPostgresAccountDeletionStore(pool)
	authService := auth.NewAuthService(clerkVerifier, newNamingProvisioner(accountService, nameFetcher, accountStore)).
		WithBans(banStore).
		WithDeletions(deletionStore)
	agentOAuth, agentSecret, err := buildAgentAccess(pool, authService)
	if err != nil {
		return routeDeps{}, err
	}
	authenticator := auth.NewAuthenticator(authService).WithAgentAllowlist(agentoauth.AllowedForAgent)
	realtimeService := realtime.NewRealtimeService()

	notificationStore := notifications.NewPostgresNotificationStore(pool)
	journeyService := notifications.NewJourneyService(notificationStore, realtimeService)
	tripPublisher := nudgingPublisher{publisher: realtimeService, nudger: journeyService}
	stayStore := stays.NewPostgresStayStore(pool)
	stayService := stays.NewStayService(stayStore, stayStore).WithNudger(journeyService)
	reviewStore := reviews.NewPostgresReviewStore(pool)
	reviewService := reviews.NewReviewService(reviewStore).WithNudger(journeyService)
	if config, enabled := reviewdigest.ConfigFromLookup(os.Getenv); enabled {
		reviewService.WithSummaries(reviewStore, reviewdigest.NewReviewDigestService(config))
	} else {
		slog.Warn("review summaries are off: ANTHROPIC_API_KEY is not set")
	}
	journeyService.WithLifecycle(stayService, reviewService)
	var searchAssistHandler *searchassist.HTTPHandler
	if config, enabled := searchassist.ConfigFromLookup(os.Getenv); enabled {
		searchAssistHandler = searchassist.NewHTTPHandler(searchassist.NewSearchAssistService(config))
	} else {
		slog.Warn("smart search is off: set SMART_SEARCH_ENABLED=true and ANTHROPIC_API_KEY to turn it on")
	}

	complianceService := compliance.NewComplianceService(compliance.NewPostgresComplianceStore(pool))

	verificationStore := verification.NewPostgresVerificationStore(pool)
	deletionService := verification.NewDeletionService(verificationStore)
	currentVerifier := verification.NewCurrentVerifier(verificationStore)

	autoMessageStore := automessages.NewPostgresAutoMessageStore(pool)
	autoMessageService := automessages.NewAutoMessageService(autoMessageStore, autoMessageStore, autoMessageStore).
		WithPublisher(realtimeService).
		WithNudger(journeyService)
	journeyService.WithAutomaticMessages(autoMessageService)

	messageService := messages.NewMessageService(messages.NewPostgresMessageStore(pool)).
		WithPublisher(realtimeService).
		WithPrivateBodies(autoMessageService).
		WithFocus(realtimeService)
	realtimeService.WithFocusListener(messageService)

	timeSkip, err := buildTimeSkip(pool, stayService, hostbilling.SecretKeyFromEnv())
	if err != nil {
		return routeDeps{}, fmt.Errorf("time skip configuration: %w", err)
	}
	skipTesters, err := testskip.TestersFromLookup(os.Getenv)
	if err != nil {
		return routeDeps{}, fmt.Errorf("time skip configuration: %w", err)
	}
	if timeSkip != nil {
		slog.Warn("test shortcuts are limited by "+testskip.TestersVariable, "who", skipTesters.Describe())
	}
	cancellationService := cancellations.NewCancellationService(
		cancellations.NewPostgresCancellationStore(pool),
		tripPublisher,
	)
	journeyService.WithUpkeep(cancellationService).WithTeamAlerts(notificationStore)
	mailConfig, mailEnabled, err := email.ConfigFromEnv()
	if err != nil {
		return routeDeps{}, fmt.Errorf("email configuration: %w", err)
	}
	if mailEnabled {
		journeyService.WithMail(notifications.NewMailService(
			notificationStore,
			resendSender{client: email.NewResendClient(mailConfig, nil)},
			accountEmails{accounts: accountStore, fetcher: nameFetcher},
			mailConfig.WebURL,
		).WithUnsubscribeLinks(mailConfig.APIURL).WithBookingDetails(notificationStore).WithPicks(notificationStore))
		if mailConfig.APIURL == "" {
			slog.Warn("reminder and message emails are off: API_PUBLIC_URL is not set")
		}
	} else {
		slog.Warn("email is off: RESEND_API_KEY is not set")
	}

	guestTiers := guesttier.NewGuestTierService(guesttier.NewPostgresGuestTierStore(pool), currentVerifier)
	guestDiscounts := hostdiscounts.NewHostDiscountService(hostdiscounts.NewPostgresHostDiscountStore(pool), guestTiers)
	hostBillingService := hostbilling.NewService(hostbilling.NewPostgresStore(pool), hostbilling.NewStripeGateway(hostbilling.SecretKeyFromEnv()))
	boostService := boosts.NewService(boosts.NewPostgresStore(pool), hostBillingService)
	pmsConnections := pms.NewPostgresConnectionStore(pool)
	cancellationService.WithHostFees(hostBillingService)
	bookingStore := bookings.NewPostgresBookingStore(pool)
	bookingService := bookings.NewBookingService(bookingStore).
		WithDiscounts(guestDiscounts).
		WithGuestTiers(guestTiers).
		WithVerification(currentVerifier).
		WithDetails(bookingStore).
		WithHostFees(hostBillingService).
		WithPublisher(tripPublisher).
		WithBans(banStore)
	trustService, err := buildTrust(pool, clerkPhones{accounts: accountStore, fetcher: nameFetcher}, currentVerifier)
	if err != nil {
		return routeDeps{}, fmt.Errorf("guest verification configuration: %w", err)
	}
	var trustHandler *trust.HTTPHandler
	if trustService != nil {
		bookingService.WithGate(trustService).WithLinkCheck(trustService)
		trustHandler = trust.NewHTTPHandler(trustService)
	}

	objectStore, err := objectstore.NewFromEnv()
	if err != nil {
		return routeDeps{}, fmt.Errorf("photo storage configuration: %w", err)
	}
	listingPhotos := listingObjectsFrom(objectStore)
	if listingPhotos != nil {
		cancellationService.WithListingPhotos(listingPhotos)
	}

	listingStore := listings.NewPostgresListingStore(pool)
	purgeDays, err := listings.PurgeDaysFrom(os.Getenv)
	if err != nil {
		return routeDeps{}, err
	}
	listingPurge := listings.NewPurgeJob(listingStore, purgeDays)
	timeZoneService, err := timezones.NewTimeZoneService()
	if err != nil {
		return routeDeps{}, err
	}
	listingService := listings.NewListingService(listingStore).
		WithTimeZones(timeZoneService).
		WithPublishing(listingStore, currentVerifier).
		WithPmsRequirement(pmsConnections).
		WithMedia(listingStore, listingPhotos)
	if config, enabled := screening.ConfigFromLookup(os.Getenv); enabled {
		listingService.WithScreening(screening.NewScreeningService(config))
	} else {
		slog.Warn("listing photos are not screened: ANTHROPIC_API_KEY is not set")
	}

	importService, signInService, err := buildPropertyImport(listingStore, listingService, pmsConnections)
	if err != nil {
		return routeDeps{}, fmt.Errorf("property system configuration: %w", err)
	}

	calendarService := calendars.NewCalendarService(
		calendars.NewPostgresCalendarStore(pool),
		calendars.NewWebFetcher(publicweb.NewClient(calendarFetchDeadline)),
	)
	bookingService.WithCalendars(calendarService)

	proofStore := proofs.NewPostgresProofStore(pool)
	proofService := proofs.NewProofService(proofStore, proofObjectsFrom(objectStore))
	userDirectory, err := usermap.NewClerkDirectory(clerkConfig.SecretKey)
	if err != nil {
		return routeDeps{}, fmt.Errorf("clerk configuration: %w", err)
	}
	proofHandler := proofs.NewHTTPHandler(proofService, proofService, proofService, proofService, proofService)

	reportService := reports.NewReportService(reports.NewPostgresReportStore(pool), proofService)

	feedbackService := feedback.NewFeedbackService(feedback.NewPostgresFeedbackStore(pool), proofService)

	profileStore := profiles.NewPostgresProfileStore(pool)
	profileService := profiles.NewProfileService(profileStore, bannerObjectsFrom(objectStore))

	accountRemover, err := auth.NewClerkAccountRemover(clerkConfig)
	if err != nil {
		return routeDeps{}, fmt.Errorf("clerk configuration: %w", err)
	}
	accountDeletionService := accountdeletion.NewAccountDeletionService(accountdeletion.Dependencies{
		Store:        deletionStore,
		SignIns:      clerkSignIns{accountRemover},
		Canceller:    cancellationService,
		IDData:       idData{deletionService},
		Disconnector: realtimeService,
	})

	publicListings := listings.NewPublicListingService(listingStore, listingPhotos).WithSearcher(listingStore).WithFeatured(listingStore)
	destinationService, err := buildDestinationService(pool)
	if err != nil {
		return routeDeps{}, err
	}
	identityHandler, err := buildIdentityProxy(accountLegalNames{accounts: accountStore, fetcher: nameFetcher})
	if err != nil {
		return routeDeps{}, err
	}
	return routeDeps{
		agentOAuth:           agentOAuth,
		agentSecret:          agentSecret,
		searchAssist:         searchAssistHandler,
		identity:             identityHandler,
		trust:                trustHandler,
		accountDeletion:      accountdeletion.NewHTTPHandler(accountDeletionService),
		accountDeletionJobs:  accountDeletionService,
		listingPurge:         listingPurge,
		database:             pool,
		origins:              origins,
		authenticate:         authenticator.Middleware,
		authenticateOptional: authenticator.Optional,
		listings: listings.NewHTTPHandler(listingService).
			WithPublisher(listingService).
			WithMedia(listingService).
			WithHostReader(listingStore).
			WithPublicReader(publicListings).
			WithFeatured(publicListings).
			WithSearch(publicListings, destinationService, destinationService),
		destinations: destinations.NewHTTPHandler(destinationService, destinationService),
		proofs:       proofHandler,
		nearby:       buildNearbyHandler(listingStore),
		reviews:      reviews.NewHTTPHandler(reviewService, reviewService).WithSummaries(reviewService),
		bookings:     bookings.NewHTTPHandler(bookingService).WithReader(bookingService).WithResponder(bookingService),
		messages:     messages.NewHTTPHandler(messageService, messageService, messageService),
		realtime: realtime.NewHTTPHandler(realtimeService, authService, origins).
			WithReceiver(messages.TypingEventKind, messages.NewTypingReceiver(messageService)),
		verification: verification.NewHTTPHandler(verificationStore, deletionService),
		compliance:   compliance.NewHTTPHandler(complianceService, complianceService, complianceService),
		profiles: profiles.NewHTTPHandler(profileService, profileService, profileService, profileService).
			WithPublicProfiles(profiles.NewPublicProfileService(profileStore, currentVerifier)),
		waitlist:      waitlist.NewHTTPHandler(waitlist.NewWaitlistService(waitlist.NewPostgresWaitlistStore(pool))),
		availability:  availability.NewHTTPHandler(availability.NewAvailabilityService(availability.NewPostgresAvailabilityStore(pool))),
		pricing:       pricing.NewHTTPHandler(pricing.NewPricingService(pricing.NewPostgresPricingStore(pool)).WithDiscounts(guestDiscounts)),
		hostDiscounts: hostdiscounts.NewHTTPHandler(guestDiscounts),
		stays:         stays.NewHTTPHandler(stayService, stayService),
		autoMessages:  automessages.NewHTTPHandler(autoMessageService),
		inbox: notifications.NewHTTPHandler(notifications.NewNotificationService(notificationStore)).WithUnsubscriber(notificationStore).
			WithPreferences(notifications.NewEmailPreferenceService(notificationStore)),
		tripUpdates: journeyService,
		cancellations: cancellations.NewHTTPHandler(cancellationService, cancellationService).
			WithListingDesk(cancellationService).
			WithTeamCanceller(cancellationService),
		userMap:        usermap.NewHTTPHandler(usermap.NewUserMapService(userDirectory, proofService)),
		teamEvents:     teamevents.NewHTTPHandler(teamevents.NewTeamEventsService(teamevents.NewPostgresTeamEventsStore(pool), proofService)),
		reports:        reports.NewHTTPHandler(reportService, reportService),
		calendars:      calendars.NewHTTPHandler(calendarService),
		calendarSync:   calendarService,
		pms:            pms.NewHTTPHandler(importService).WithSignIns(signInService).WithConnectionCheck(pmsConnections),
		hostBilling:    hostbilling.NewHTTPHandler(hostBillingService),
		hostBillingJob: hostBillingService,
		boosts:         boosts.NewHTTPHandler(boostService),
		boostJob:       boostService,
		feedback:       feedback.NewHTTPHandler(feedbackService, feedbackService),
		wishlists:      wishlists.NewHTTPHandler(wishlists.NewWishlistService(wishlists.NewPostgresWishlistStore(pool))),
		timeSkip:       timeSkip,
		idSkip:         buildIDSkip(pool, verificationStore, timeSkip != nil),
		skipTesters:    skipTesters,
		bans:           bans.NewHTTPHandler(bans.NewBanService(banStore, proofService, realtimeService)),
	}, nil
}

func buildTimeSkip(pool *pgxpool.Pool, stayService *stays.StayService, stripeKey string) (*testskip.HTTPHandler, error) {
	enabled, err := testskip.Enabled(os.Getenv, stripeKey)
	if err != nil || !enabled {
		return nil, err
	}
	slog.Warn("test time skip is on: listed testers can move the dates of their own bookings")
	return testskip.NewHTTPHandler(testskip.NewTimeSkipService(testskip.NewPostgresTimeSkipStore(pool), stayService)), nil
}

func buildIDSkip(pool *pgxpool.Pool, passes testskip.PassRecorder, enabled bool) *testskip.IDSkipHTTPHandler {
	if !enabled {
		return nil
	}
	slog.Warn("test ID skip is on: listed testers can pass their own ID check without sending an ID")
	return testskip.NewIDSkipHTTPHandler(testskip.NewIDSkipService(passes))
}

func buildPropertyImport(listingStore *listings.PostgresListingStore, listingService *listings.ListingService, connections pms.ConnectionRecorder) (*pms.ImportService, *pms.SignInService, error) {
	apps, err := pms.AppsFromLookup(os.Getenv)
	if err != nil {
		return nil, nil, err
	}
	signIns, err := pms.NewSignInService(apps)
	if err != nil {
		return nil, nil, err
	}
	sources := map[pms.ProviderName]pms.Source{
		pms.Lodgify:  pms.NewLodgifySource(),
		pms.Hostaway: pms.NewHostawaySource(),
	}
	for _, app := range apps {
		sources[app.Provider] = app.Source
	}
	importer := pms.NewImportService(sources, listingStore, listingService, pms.NewWebPhotoFetcher(publicweb.NewClient(photoDownloadDeadline))).WithSignIns(signIns).WithConnections(connections)
	return importer, signIns, nil
}

type realtimePublisher interface {
	Publish(userID uuid.UUID, kind string, payload any)
}

type nudger interface {
	Nudge()
}

type nudgingPublisher struct {
	publisher realtimePublisher
	nudger    nudger
}

func (trip nudgingPublisher) Publish(userID uuid.UUID, kind string, payload any) {
	trip.publisher.Publish(userID, kind, payload)
	trip.nudger.Nudge()
}

type resendSender struct{ client *email.ResendClient }

func (sender resendSender) Send(ctx context.Context, message notifications.Email) error {
	return sender.client.Send(ctx, email.Message{
		To:             message.To,
		Subject:        message.Subject,
		Text:           message.Text,
		HTML:           message.HTML,
		IdempotencyKey: message.IdempotencyKey,
		UnsubscribeURL: message.UnsubscribeURL,
	})
}

// buildDestinationService resolves search text to places. Regions come from the
// reviewed catalog, towns and states from the published listings, and anything
// else from Geoapify when GEOAPIFY_API_KEY is set.
func buildDestinationService(pool *pgxpool.Pool) (*destinations.DestinationService, error) {
	catalog, err := destinations.NewEmbeddedCatalog()
	if err != nil {
		return nil, err
	}
	var geocoder destinations.Geocoder
	if config := destinations.ConfigFromEnv(); config.APIKey != "" {
		geocoder = destinations.NewGeoapifyGeocoder(config, nil)
	}
	return destinations.NewDestinationService(catalog, destinations.NewPostgresDestinationStore(pool), geocoder), nil
}

func buildNearbyHandler(listingStore *listings.PostgresListingStore) *nearby.HTTPHandler {
	config := nearby.ConfigFromEnv()
	if !config.Configured() {
		slog.Warn("Nearby places are disabled: GEOAPIFY_API_KEY is not set")
		return nil
	}
	service := nearby.NewNearbyService(
		listingLocations{reader: listings.NewPublicListingService(listingStore, nil)},
		nearby.NewGeoapifySource(config, nil),
	)
	return nearby.NewHTTPHandler(service)
}

type publishedListingReader interface {
	GetPublished(ctx context.Context, id uuid.UUID) (listings.PublicListing, error)
}

type listingLocations struct{ reader publishedListingReader }

func (locations listingLocations) Location(ctx context.Context, listingID uuid.UUID) (nearby.Point, error) {
	listing, err := locations.reader.GetPublished(ctx, listingID)
	if errors.Is(err, listings.ErrListingNotFound) {
		return nearby.Point{}, nearby.ErrListingNotFound
	}
	if err != nil {
		return nearby.Point{}, err
	}
	return nearby.Point{Latitude: listing.Location.Latitude, Longitude: listing.Location.Longitude}, nil
}

func allowedOrigins() ([]string, error) {
	var origins []string
	if err := json.Unmarshal([]byte(os.Getenv("ALLOWED_ORIGINS")), &origins); err != nil {
		return nil, err
	}
	return origins, nil
}

func installMonitoring() func() {
	flush, err := monitoring.Install(monitoring.ConfigFromEnv())
	if err != nil {
		slog.Warn("Error monitoring is disabled", "error", err)
	}
	return flush
}

type objectRemover interface {
	Remove(ctx context.Context, key string) error
}

type bannerObjects struct{ store objectstore.Store }

func bannerObjectsFrom(store objectstore.Store) profiles.ObjectStore {
	if store == nil {
		return nil
	}
	return bannerObjects{store: store}
}

func (objects bannerObjects) PresignUpload(ctx context.Context, key, contentType string, sizeBytes int64, expires time.Duration) (string, error) {
	return objects.store.PresignUpload(ctx, key, contentType, sizeBytes, expires)
}

func (objects bannerObjects) PresignDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	return objects.store.PresignDownload(ctx, key, expires)
}

func (objects bannerObjects) Stat(ctx context.Context, key string) (profiles.ObjectInfo, error) {
	info, err := objects.store.Stat(ctx, key)
	if err != nil {
		return profiles.ObjectInfo{}, err
	}
	return profiles.ObjectInfo{Size: info.Size, ContentType: info.ContentType}, nil
}

func (objects bannerObjects) Remove(ctx context.Context, key string) error {
	remover, ok := objects.store.(objectRemover)
	if !ok {
		return nil
	}
	return remover.Remove(ctx, key)
}

type proofObjects struct{ store objectstore.Store }

func proofObjectsFrom(store objectstore.Store) proofs.ObjectStore {
	if store == nil {
		return nil
	}
	return proofObjects{store: store}
}

func (objects proofObjects) PresignUpload(ctx context.Context, key, contentType string, sizeBytes int64, expires time.Duration) (string, error) {
	return objects.store.PresignUpload(ctx, key, contentType, sizeBytes, expires)
}

func (objects proofObjects) PresignDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	return objects.store.PresignDownload(ctx, key, expires)
}

func (objects proofObjects) Stat(ctx context.Context, key string) (proofs.ObjectInfo, error) {
	info, err := objects.store.Stat(ctx, key)
	if err != nil {
		return proofs.ObjectInfo{}, err
	}
	return proofs.ObjectInfo{Size: info.Size, ContentType: info.ContentType}, nil
}

func (objects proofObjects) Copy(ctx context.Context, from, to string, maxBytes int64) error {
	content, ok := objects.store.(objectContent)
	if !ok {
		return errors.New("object storage cannot copy documents")
	}
	info, err := objects.store.Stat(ctx, from)
	if err != nil {
		return err
	}
	data, err := content.Read(ctx, from, maxBytes)
	if err != nil {
		return err
	}
	return content.Write(ctx, to, info.ContentType, data)
}

func (objects proofObjects) Remove(ctx context.Context, key string) error {
	remover, ok := objects.store.(objectRemover)
	if !ok {
		return nil
	}
	return remover.Remove(ctx, key)
}

type objectContent interface {
	Read(ctx context.Context, key string, maxBytes int64) ([]byte, error)
	Write(ctx context.Context, key, contentType string, data []byte) error
}

type cacheableDownloader interface {
	PresignCacheableDownload(ctx context.Context, key string, expires time.Duration) (string, error)
}

type cacheableDownloads struct{ store objectstore.Store }

func (downloads cacheableDownloads) PresignDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	if cacheable, ok := downloads.store.(cacheableDownloader); ok {
		return cacheable.PresignCacheableDownload(ctx, key, expires)
	}
	return downloads.store.PresignDownload(ctx, key, expires)
}

type listingObjects struct {
	store     objectstore.Store
	downloads *listings.ReusedPhotoSigner
}

func listingObjectsFrom(store objectstore.Store) listings.PhotoObjects {
	if store == nil {
		return nil
	}
	return listingObjects{store: store, downloads: listings.NewReusedPhotoSigner(cacheableDownloads{store: store})}
}

func (objects listingObjects) PresignUpload(ctx context.Context, key, contentType string, sizeBytes int64, expires time.Duration) (string, error) {
	return objects.store.PresignUpload(ctx, key, contentType, sizeBytes, expires)
}

func (objects listingObjects) PresignDownload(ctx context.Context, key string, expires time.Duration) (string, error) {
	return objects.downloads.PresignDownload(ctx, key, expires)
}

func (objects listingObjects) Stat(ctx context.Context, key string) (listings.ObjectInfo, error) {
	info, err := objects.store.Stat(ctx, key)
	if err != nil {
		return listings.ObjectInfo{}, err
	}
	return listings.ObjectInfo{Size: info.Size, ContentType: info.ContentType}, nil
}

func (objects listingObjects) Read(ctx context.Context, key string, maxBytes int64) ([]byte, error) {
	content, ok := objects.store.(objectContent)
	if !ok {
		return nil, errors.New("storage cannot read objects")
	}
	return content.Read(ctx, key, maxBytes)
}

func (objects listingObjects) Write(ctx context.Context, key, contentType string, data []byte) error {
	content, ok := objects.store.(objectContent)
	if !ok {
		return errors.New("storage cannot write objects")
	}
	return content.Write(ctx, key, contentType, data)
}

func (objects listingObjects) Remove(ctx context.Context, key string) error {
	remover, ok := objects.store.(objectRemover)
	if !ok {
		return nil
	}
	return remover.Remove(ctx, key)
}

func buildDocumentRetention(pool *pgxpool.Pool) (*proofs.FileRetentionService, error) {
	objectStore, err := objectstore.NewFromEnv()
	if err != nil {
		return nil, fmt.Errorf("document storage configuration: %w", err)
	}
	var files proofs.FileRemover
	if remover, ok := objectStore.(objectRemover); ok {
		files = remover
	}
	return proofs.NewFileRetentionService(proofs.NewPostgresProofStore(pool), files), nil
}

type documentReader interface {
	Read(ctx context.Context, key string, maxBytes int64) ([]byte, error)
}

func buildProofScan(pool *pgxpool.Pool) *proofscan.Service {
	if !proofscan.Enabled(os.Getenv) {
		return nil
	}
	if missing := proofscan.MissingTools(); len(missing) > 0 {
		slog.Warn("ownership documents are not scanned: OCR tools are missing", "missing", missing)
		return nil
	}
	objectStore, err := objectstore.NewFromEnv()
	if err != nil {
		slog.Warn("ownership documents are not scanned: document storage is not configured", "error", err)
		return nil
	}
	reader, ok := objectStore.(documentReader)
	if !ok {
		slog.Warn("ownership documents are not scanned: document storage cannot be read")
		return nil
	}
	return proofscan.NewService(proofscan.NewPostgresStore(pool, proofscan.AutoApproveEnabled(os.Getenv)), reader, proofscan.NewCommandExtractor())
}

func buildVerificationPauses(pool *pgxpool.Pool) *verification.VerificationPauseService {
	return verification.NewVerificationPauseService(verification.NewPostgresVerificationStore(pool))
}

func buildRedactionService(pool *pgxpool.Pool) (*verification.RedactionService, error) {
	redactionConfig, err := verification.RedactionConfigFromEnv()
	if err != nil {
		return nil, fmt.Errorf("ID retention configuration: %w", err)
	}
	return verification.NewRedactionService(verification.NewPostgresVerificationStore(pool), redactionConfig), nil
}

// buildIdentityProxy returns nil (routes unmounted) until the native ID
// check's service URL and secret are set.
func buildIdentityProxy(names identityproxy.NameSource) (*identityproxy.HTTPHandler, error) {
	config, enabled, err := identityproxy.ConfigFromLookup(os.Getenv)
	if err != nil {
		return nil, fmt.Errorf("identity service configuration: %w", err)
	}
	if !enabled {
		slog.Warn("nobody can verify their ID: IDENTITY_SERVICE_URL is not set")
		return nil, nil
	}
	client := identityproxy.NewClient(config)
	// Logs "Identity service reachable" (or why not) shortly after start-up.
	go client.LogReachability(context.Background())
	return identityproxy.NewHTTPHandler(client).WithNames(names), nil
}

// buildAgentAccess turns on sign-in for AI agents. It needs API_PUBLIC_URL and
// APP_WEB_URL (the addresses agents and guests are sent to). Without them the
// agent endpoints stay off. With them, AGENT_CONFIRM_SECRET is required too:
// a random per-process secret would break booking confirmations as soon as a
// second instance runs.
func buildAgentAccess(pool *pgxpool.Pool, authService *auth.AuthService) (*agentoauth.HTTPHandler, []byte, error) {
	apiURL, webURL := strings.TrimSpace(os.Getenv("API_PUBLIC_URL")), strings.TrimSpace(os.Getenv("APP_WEB_URL"))
	if apiURL == "" || webURL == "" {
		slog.Warn("AI agent access is off: API_PUBLIC_URL and APP_WEB_URL must both be set")
		return nil, nil, nil
	}
	secret := strings.TrimSpace(os.Getenv("AGENT_CONFIRM_SECRET"))
	if len(secret) < 32 {
		return nil, nil, errors.New("AGENT_CONFIRM_SECRET must be set to at least 32 characters when AI agent access is on")
	}
	oauth := agentoauth.NewService(agentoauth.NewPostgresStore(pool))
	authService.WithAgentTokens(oauth)
	return agentoauth.NewHTTPHandler(oauth, apiURL, webURL), []byte(secret), nil
}
