package main

import (
	"context"
	"io"
	"net/http"
	"os"
	"strings"

	"github.com/BetterGuests/BetterGuests-Server/internal/accountdeletion"
	"github.com/BetterGuests/BetterGuests-Server/internal/agentapi"
	"github.com/BetterGuests/BetterGuests-Server/internal/agentoauth"
	"github.com/BetterGuests/BetterGuests-Server/internal/automessages"
	"github.com/BetterGuests/BetterGuests-Server/internal/availability"
	"github.com/BetterGuests/BetterGuests-Server/internal/bans"
	"github.com/BetterGuests/BetterGuests-Server/internal/bookings"
	"github.com/BetterGuests/BetterGuests-Server/internal/boosts"
	"github.com/BetterGuests/BetterGuests-Server/internal/calendars"
	"github.com/BetterGuests/BetterGuests-Server/internal/cancellations"
	"github.com/BetterGuests/BetterGuests-Server/internal/compliance"
	"github.com/BetterGuests/BetterGuests-Server/internal/destinations"
	"github.com/BetterGuests/BetterGuests-Server/internal/feedback"
	"github.com/BetterGuests/BetterGuests-Server/internal/hostbilling"
	"github.com/BetterGuests/BetterGuests-Server/internal/hostdiscounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/identityproxy"
	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
	"github.com/BetterGuests/BetterGuests-Server/internal/messages"
	"github.com/BetterGuests/BetterGuests-Server/internal/middleware"
	"github.com/BetterGuests/BetterGuests-Server/internal/nearby"
	"github.com/BetterGuests/BetterGuests-Server/internal/notifications"
	"github.com/BetterGuests/BetterGuests-Server/internal/pms"
	"github.com/BetterGuests/BetterGuests-Server/internal/pricing"
	"github.com/BetterGuests/BetterGuests-Server/internal/profiles"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofs"
	"github.com/BetterGuests/BetterGuests-Server/internal/realtime"
	"github.com/BetterGuests/BetterGuests-Server/internal/reports"
	"github.com/BetterGuests/BetterGuests-Server/internal/reviews"
	"github.com/BetterGuests/BetterGuests-Server/internal/searchassist"
	"github.com/BetterGuests/BetterGuests-Server/internal/stays"
	"github.com/BetterGuests/BetterGuests-Server/internal/teamevents"
	"github.com/BetterGuests/BetterGuests-Server/internal/testskip"
	"github.com/BetterGuests/BetterGuests-Server/internal/trust"
	"github.com/BetterGuests/BetterGuests-Server/internal/usermap"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/BetterGuests/BetterGuests-Server/internal/waitlist"
	"github.com/BetterGuests/BetterGuests-Server/internal/wishlists"
	"github.com/go-chi/cors"
)

type routeDeps struct {
	agentOAuth           *agentoauth.HTTPHandler
	agentSecret          []byte
	agentService         agentService
	database             databasePinger
	origins              []string
	authenticate         func(http.Handler) http.Handler
	authenticateOptional func(http.Handler) http.Handler
	accountDeletion      *accountdeletion.HTTPHandler
	accountDeletionJobs  *accountdeletion.AccountDeletionService
	listingPurge         *listings.PurgeJob
	agentCleanup         *agentoauth.CleanupJob
	listings             *listings.HTTPHandler
	proofs               *proofs.HTTPHandler
	nearby               *nearby.HTTPHandler
	destinations         *destinations.HTTPHandler
	reviews              *reviews.HTTPHandler
	bookings             *bookings.HTTPHandler
	verification         *verification.HTTPHandler
	identity             *identityproxy.HTTPHandler
	trust                *trust.HTTPHandler
	compliance           *compliance.HTTPHandler
	profiles             *profiles.HTTPHandler
	messages             *messages.HTTPHandler
	realtime             *realtime.HTTPHandler
	waitlist             *waitlist.HTTPHandler
	availability         *availability.HTTPHandler
	pricing              *pricing.HTTPHandler
	hostDiscounts        *hostdiscounts.HTTPHandler
	stays                *stays.HTTPHandler
	autoMessages         *automessages.HTTPHandler
	inbox                *notifications.HTTPHandler
	tripUpdates          backgroundJob
	cancellations        *cancellations.HTTPHandler
	userMap              *usermap.HTTPHandler
	teamEvents           *teamevents.HTTPHandler
	reports              *reports.HTTPHandler
	feedback             *feedback.HTTPHandler
	timeSkip             *testskip.HTTPHandler
	idSkip               *testskip.IDSkipHTTPHandler
	skipTesters          testskip.Testers
	bans                 *bans.HTTPHandler
	pms                  *pms.HTTPHandler
	hostBilling          *hostbilling.HTTPHandler
	hostBillingJob       *hostbilling.Service
	boosts               *boosts.HTTPHandler
	boostJob             backgroundJob
	calendars            *calendars.HTTPHandler
	calendarSync         backgroundJob
	searchAssist         *searchassist.HTTPHandler
	wishlists            *wishlists.HTTPHandler
}

type backgroundJob interface {
	Run(ctx context.Context)
}

func routes(deps routeDeps) http.Handler {
	mux := http.NewServeMux()
	mux.HandleFunc("GET /health", health)
	mux.HandleFunc("GET /ready", ready(deps.database))
	deps.mountVerification(mux)
	deps.mountPublicListings(mux)
	deps.mountFeatures(mux)
	deps.mountSearchAssist(mux)
	deps.mountNearby(mux)
	deps.mountDestinations(mux)
	deps.mountAvailability(mux)
	deps.mountRealtime(mux)
	deps.mountWaitlist(mux)
	deps.mountListingReviews(mux)
	deps.mountListingQuotes(mux)
	deps.mountPublicProfiles(mux)
	deps.mountCalendarExport(mux)
	deps.mountEmailUnsubscribe(mux)
	deps.mountAuthenticatedAPI(mux)
	handler := withMiddleware(mux, deps.origins)
	deps.mountAgentAccess(mux, handler)
	return handler
}

// mountAgentAccess serves the MCP endpoint and the OAuth sign-in agents use. The
// MCP tools call back into the finished handler, so every normal rule applies.
func (deps routeDeps) mountAgentAccess(mux *http.ServeMux, upstream http.Handler) {
	if deps.agentOAuth == nil {
		return
	}
	oauth := deps.agentOAuth
	mountOpenAIChallenge(mux, os.Getenv("OPENAI_APPS_CHALLENGE"))
	mux.HandleFunc("GET /.well-known/oauth-protected-resource", oauth.ProtectedResource)
	mux.HandleFunc("GET /.well-known/oauth-protected-resource/mcp", oauth.ProtectedResource)
	mux.HandleFunc("GET /.well-known/oauth-authorization-server", oauth.ServerMetadata)
	mux.Handle("POST /oauth/register", perAccountFunc(oauthRegisterBudget, oauth.Register))
	mux.Handle("POST /oauth/token", perAccountFunc(oauthTokenBudget, oauth.Token))
	mux.HandleFunc("GET /oauth/authorize", oauth.Authorize)
	mux.Handle("GET /api/v1/oauth/authorization", perAccountFunc(oauthRegisterBudget, oauth.Describe))
	mux.Handle("/mcp", perAccount(agentCallBudget, deps.mcpHandler(oauth.ResourceMetadataURL(), upstream)))
}

func (deps routeDeps) mcpHandler(metadataURL string, upstream http.Handler) http.Handler {
	if deps.agentService.proxy != nil {
		return deps.agentService.proxy
	}
	agent := agentapi.New(metadataURL, deps.agentSecret)
	agent.SetUpstream(upstream)
	return agent
}

func mountOpenAIChallenge(mux *http.ServeMux, token string) {
	token = strings.TrimSpace(token)
	if token == "" {
		return
	}
	mux.HandleFunc("GET /.well-known/openai-apps-challenge", func(w http.ResponseWriter, _ *http.Request) {
		w.Header().Set("Content-Type", "text/plain; charset=utf-8")
		_, _ = io.WriteString(w, token)
	})
}

func (deps routeDeps) mountVerification(mux *http.ServeMux) {
	if deps.verification == nil || deps.authenticate == nil {
		return
	}
	mux.Handle("DELETE /api/v1/verification/data", deps.authenticate(http.HandlerFunc(deps.verification.DeleteIDData)))
}

func (deps routeDeps) mountPublicListings(mux *http.ServeMux) {
	if deps.listings == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/listings", deps.listings.ListListings)
	mux.HandleFunc("GET /api/v1/listings/featured", deps.listings.Featured)
	mux.Handle("GET /api/v1/listings/search", limitDestinationSearch(deps.listings.Search))
	mux.HandleFunc("GET /api/v1/listings/{listing_id}", deps.listings.GetListing)
	mux.HandleFunc("GET /api/v1/listings/{listing_id}/cover", deps.listings.Cover)
}

func (deps routeDeps) mountFeatures(mux *http.ServeMux) {
	mux.HandleFunc("GET /api/v1/features", deps.features)
}

func (deps routeDeps) mountSearchAssist(mux *http.ServeMux) {
	if deps.searchAssist == nil {
		return
	}
	mux.Handle("POST /api/v1/search/interpret", limitSearchAssist(deps.searchAssist.Interpret))
}

func (deps routeDeps) mountDestinations(mux *http.ServeMux) {
	if deps.destinations == nil {
		return
	}
	mux.Handle("GET /api/v1/destinations/suggest", limitDestinationSearch(deps.destinations.Suggest))
	mux.Handle("GET /api/v1/destinations/resolve", limitDestinationSearch(deps.destinations.Resolve))
}

func (deps routeDeps) mountNearby(mux *http.ServeMux) {
	if deps.nearby == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/listings/{listing_id}/nearby", deps.nearby.Search)
}

func (deps routeDeps) mountAvailability(mux *http.ServeMux) {
	if deps.availability == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/listings/{listing_id}/booked-dates", deps.availability.ListBookedDates)
}

func (deps routeDeps) mountListingQuotes(mux *http.ServeMux) {
	if deps.pricing == nil {
		return
	}
	quote := http.Handler(http.HandlerFunc(deps.pricing.Quote))
	if deps.authenticateOptional != nil {
		quote = deps.authenticateOptional(quote)
	}
	mux.Handle("GET /api/v1/listings/{listing_id}/quote", quote)
}

func (deps routeDeps) mountListingReviews(mux *http.ServeMux) {
	if deps.reviews == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/listings/{listing_id}/reviews", deps.reviews.ListingReviews)
	mux.HandleFunc("GET /api/v1/listings/{listing_id}/reviews/summary", deps.reviews.ListingReviewSummary)
	mux.HandleFunc("GET /api/v1/reviews", deps.reviews.ReviewsForListings)
}

func (deps routeDeps) mountPublicProfiles(mux *http.ServeMux) {
	if deps.profiles == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/users/{user_id}", deps.profiles.GetPublicProfile)
}

func (deps routeDeps) mountCalendarExport(mux *http.ServeMux) {
	if deps.calendars == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/calendars/{file}", deps.calendars.Export)
}

func (deps routeDeps) mountEmailUnsubscribe(mux *http.ServeMux) {
	if deps.inbox == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/email/unsubscribe", deps.inbox.UnsubscribePage)
	mux.HandleFunc("POST /api/v1/email/unsubscribe", deps.inbox.Unsubscribe)
}

func (deps routeDeps) mountRealtime(mux *http.ServeMux) {
	if deps.realtime == nil {
		return
	}
	mux.HandleFunc("GET /api/v1/realtime", deps.realtime.Connect)
}

func (deps routeDeps) mountWaitlist(mux *http.ServeMux) {
	if deps.waitlist == nil {
		return
	}
	mux.Handle("POST /api/v1/waitlist", perAccountFunc(waitlistJoinBudget, deps.waitlist.Join))
}

func (deps routeDeps) mountAuthenticatedAPI(mux *http.ServeMux) {
	if deps.authenticate == nil {
		return
	}
	api := http.NewServeMux()
	if deps.agentOAuth != nil {
		api.Handle("POST /api/v1/oauth/consent", perAccountFunc(oauthConsentBudget, deps.agentOAuth.Consent))
		api.HandleFunc("GET /api/v1/oauth/connections", deps.agentOAuth.Connections)
		api.Handle("DELETE /api/v1/oauth/connections/{client_id}", perAccountFunc(oauthConsentBudget, deps.agentOAuth.Disconnect))
	}
	api.HandleFunc("GET /api/v1/compliance/status", deps.compliance.GetStatus)
	api.HandleFunc("POST /api/v1/compliance/age", deps.compliance.ConfirmAge)
	api.HandleFunc("POST /api/v1/compliance/consents", deps.compliance.GrantConsent)
	api.Handle("POST /api/v1/listings", perAccount(listingCreateBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.CreateListing))))
	if deps.calendars != nil {
		api.HandleFunc("GET /api/v1/listings/{listing_id}/calendar-sync", deps.calendars.Overview)
		api.Handle("POST /api/v1/listings/{listing_id}/calendar-sync/feeds", perAccount(calendarSyncBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.AddFeed))))
		api.Handle("POST /api/v1/listings/{listing_id}/calendar-sync/feeds/{feed_id}/refresh", perAccount(calendarSyncBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.Refresh))))
		api.Handle("DELETE /api/v1/listings/{listing_id}/calendar-sync/feeds/{feed_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.RemoveFeed)))
		api.Handle("POST /api/v1/listings/{listing_id}/calendar-sync/link", perAccount(calendarSyncBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.ResetLink))))
		api.Handle("POST /api/v1/listings/{listing_id}/calendar-sync/blocks", perAccount(calendarSyncBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.Block))))
		api.Handle("DELETE /api/v1/listings/{listing_id}/calendar-sync/blocks/{block_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.calendars.Unblock)))
	}
	if deps.identity != nil {
		// Native ID check (docs/identity/API_REFERENCE.md). Mounted only when
		// IDENTITY_SERVICE_URL is set; every call is forwarded, signed, to the
		// private identity-verification service.
		api.Handle("POST /api/v1/identity/sessions", perAccount(idSessionBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.identity.Start))))
		api.Handle("POST /api/v1/identity/sessions/claim", perAccountFunc(idClaimBudget, deps.identity.Claim))
		api.HandleFunc("GET /api/v1/identity/sessions/{session_id}/status", deps.identity.SessionStatus)
		api.Handle("POST /api/v1/identity/sessions/{session_id}/upload", perAccountFunc(idUploadBudget, deps.identity.Upload))
		api.Handle("POST /api/v1/identity/sessions/{session_id}/submit", perAccountFunc(idSessionBudget, deps.identity.Submit))
		api.Handle("POST /api/v1/identity/sessions/{session_id}/cancel", perAccountFunc(idSessionBudget, deps.identity.Cancel))
		api.HandleFunc("GET /api/v1/identity/status", deps.identity.Status)
		api.HandleFunc("GET /api/v1/identity/requirements", deps.identity.Requirements)
		api.Handle("GET /api/v1/admin/identity/reviews", perAccountFunc(idReviewBudget, deps.identity.ReviewQueue))
		api.Handle("GET /api/v1/admin/identity/reviews/{session_id}", perAccountFunc(idReviewBudget, deps.identity.ReviewItem))
		api.Handle("GET /api/v1/admin/identity/reviews/{session_id}/documents/{document_id}", perAccountFunc(idReviewBudget, deps.identity.ReviewPhoto))
		api.Handle("POST /api/v1/admin/identity/reviews/{session_id}/decision", perAccountFunc(idReviewBudget, deps.identity.Decide))
		api.Handle("POST /api/v1/admin/identity/reviews/{session_id}/hold", perAccountFunc(idReviewBudget, deps.identity.LegalHold))
	}
	if deps.trust != nil {
		// Progressive guest verification (docs/trust/PROGRESSIVE_VERIFICATION.md).
		// Mounted only when GUEST_VERIFICATION=progressive.
		api.HandleFunc("GET /api/v1/trust/status", deps.trust.Status)
		api.Handle("POST /api/v1/trust/phone", perAccountFunc(idSessionBudget, deps.trust.SyncPhone))
		api.Handle("POST /api/v1/trust/agreement", perAccountFunc(idSessionBudget, deps.trust.AcceptAgreement))
		api.Handle("GET /api/v1/trust/requirements", perAccountFunc(accountWritesBudget, deps.trust.Requirements))
		api.HandleFunc("GET /api/v1/listings/{listing_id}/guest-id-requirement", deps.trust.ListingRequirement)
		api.Handle("PUT /api/v1/listings/{listing_id}/guest-id-requirement", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.trust.ListingRequirement))))
		api.Handle("PUT /api/v1/admin/accounts/{account_id}/id-requirement", perAccountFunc(idReviewBudget, deps.trust.TeamRequirement))
		api.Handle("PUT /api/v1/admin/accounts/{account_id}/link-clearance", perAccountFunc(idReviewBudget, deps.trust.LinkClearance))
	}
	if deps.pms != nil {
		api.HandleFunc("GET /api/v1/hosting/pms/providers", deps.pms.Providers)
		api.Handle("POST /api/v1/hosting/pms/authorize", perAccount(pmsSignInBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.pms.Authorize))))
		api.Handle("POST /api/v1/hosting/pms/connect", perAccount(pmsSignInBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.pms.Connect))))
		api.Handle("POST /api/v1/hosting/pms/preview", perAccount(pmsPreviewBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.pms.Preview))))
		api.Handle("POST /api/v1/hosting/pms/import", perAccount(pmsImportBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.pms.Import))))
	}
	api.HandleFunc("GET /api/v1/hosting/billing", deps.hostBilling.Summary)
	api.Handle("POST /api/v1/hosting/billing/setup", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.hostBilling.StartSetup))))
	api.Handle("POST /api/v1/hosting/billing/card", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.hostBilling.FinishSetup))))
	api.HandleFunc("GET /api/v1/hosting/boosts", deps.boosts.Overview)
	api.Handle("POST /api/v1/hosting/listings/{listing_id}/boost", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.boosts.Purchase))))
	api.Handle("DELETE /api/v1/hosting/listings/{listing_id}/boost", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.boosts.StopRenewing))))
	api.Handle("PUT /api/v1/hosting/listings/{listing_id}/boost", perAccount(accountWritesBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.boosts.ResumeRenewing))))
	api.Handle("POST /api/v1/listings/{listing_id}/publish", perAccount(listingPublishBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.PublishListing))))
	api.Handle("POST /api/v1/listings/{listing_id}/proof/uploads", perAccount(proofUploadBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.proofs.RequestUpload))))
	api.Handle("POST /api/v1/listings/{listing_id}/proof", perAccount(proofUploadBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.proofs.Submit))))
	api.HandleFunc("GET /api/v1/listings/{listing_id}/proof", deps.proofs.Status)
	api.HandleFunc("GET /api/v1/listings/{listing_id}/setup", deps.listings.GetSetup)
	api.Handle("POST /api/v1/listings/{listing_id}/photos/uploads", perAccount(photoUploadBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.RequestPhotoUpload))))
	api.Handle("POST /api/v1/listings/{listing_id}/photos", perAccount(photoUploadBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.AddPhoto))))
	api.Handle("DELETE /api/v1/listings/{listing_id}/photos/{photo_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.RemovePhoto)))
	api.Handle("PUT /api/v1/listings/{listing_id}/photos/order", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.ReorderPhotos)))
	api.Handle("PUT /api/v1/listings/{listing_id}/rules", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.SetRules)))
	api.Handle("PUT /api/v1/listings/{listing_id}/price", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.SetPrice)))
	api.Handle("PUT /api/v1/listings/{listing_id}/minimum-nights", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.SetMinimumNights)))
	if deps.pricing != nil {
		api.HandleFunc("GET /api/v1/listings/{listing_id}/night-rates", deps.pricing.Rates)
	}
	if deps.hostDiscounts != nil {
		api.HandleFunc("GET /api/v1/hosting/discount-tiers", deps.hostDiscounts.Get)
		api.HandleFunc("GET /api/v1/guest/listing-discounts", deps.hostDiscounts.GuestListingDiscounts)
		api.Handle("PUT /api/v1/hosting/discount-tiers", deps.compliance.RequireAdult(http.HandlerFunc(deps.hostDiscounts.Put)))
	}
	api.Handle("DELETE /api/v1/listings/{listing_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.listings.DeleteListing)))
	api.HandleFunc("GET /api/v1/admin/me", deps.proofs.Me)
	api.HandleFunc("GET /api/v1/admin/user-map", deps.userMap.Summary)
	api.HandleFunc("GET /api/v1/admin/events", deps.teamEvents.Feed)
	api.HandleFunc("GET /api/v1/admin/property-proofs", deps.proofs.ListForReview)
	api.HandleFunc("POST /api/v1/admin/property-proofs/{proof_id}/revoke", deps.proofs.Revoke)
	api.HandleFunc("POST /api/v1/admin/property-proofs/{proof_id}/overturn", deps.proofs.Overturn)
	api.HandleFunc("POST /api/v1/admin/property-proofs/{proof_id}/erase", deps.proofs.Erase)
	api.HandleFunc("POST /api/v1/admin/property-proofs/{proof_id}/decision", deps.proofs.Decide)
	api.Handle("POST /api/v1/reviews", perAccountFunc(reviewBudget, deps.reviews.CreateReview))
	api.HandleFunc("GET /api/v1/reviews/pending", deps.reviews.PendingReviews)
	api.HandleFunc("GET /api/v1/reviews/about-me", deps.reviews.ReviewsAboutMe)
	api.HandleFunc("GET /api/v1/bookings/{booking_id}/reviews", deps.reviews.BookingReviews)
	api.HandleFunc("GET /api/v1/hosting/conversations/{conversation_id}/guest-reviews", deps.reviews.ConversationGuestReviews)
	api.HandleFunc("GET /api/v1/hosting/bookings/{booking_id}/guest-reviews", deps.reviews.BookingGuestReviews)
	api.HandleFunc("GET /api/v1/hosting/bookings/{booking_id}/guest-reviews/summary", deps.reviews.BookingGuestReviewSummary)
	api.HandleFunc("GET /api/v1/bookings/{booking_id}/stay", deps.stays.GetStay)
	api.HandleFunc("POST /api/v1/bookings/{booking_id}/check-in", deps.stays.CheckIn)
	api.HandleFunc("POST /api/v1/bookings/{booking_id}/check-out", deps.stays.CheckOut)
	api.HandleFunc("GET /api/v1/listings/{listing_id}/arrival-guide", deps.stays.GetGuide)
	api.Handle("PUT /api/v1/listings/{listing_id}/arrival-guide", deps.compliance.RequireAdult(http.HandlerFunc(deps.stays.SaveGuide)))
	api.HandleFunc("GET /api/v1/listings/{listing_id}/auto-messages", deps.autoMessages.List)
	api.Handle("POST /api/v1/listings/{listing_id}/auto-messages", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Create)))
	api.Handle("PUT /api/v1/listings/{listing_id}/auto-messages/{auto_message_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Update)))
	api.Handle("DELETE /api/v1/listings/{listing_id}/auto-messages/{auto_message_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Delete)))
	api.HandleFunc("GET /api/v1/auto-messages", deps.autoMessages.List)
	api.Handle("POST /api/v1/auto-messages", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Create)))
	api.Handle("PUT /api/v1/auto-messages/{auto_message_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Update)))
	api.Handle("DELETE /api/v1/auto-messages/{auto_message_id}", deps.compliance.RequireAdult(http.HandlerFunc(deps.autoMessages.Delete)))
	api.HandleFunc("GET /api/v1/bookings/{booking_id}/cancellation", deps.cancellations.Options)
	api.HandleFunc("POST /api/v1/bookings/{booking_id}/cancellation", deps.cancellations.Cancel)
	api.Handle("POST /api/v1/bookings/{booking_id}/report", perAccountFunc(stayReportBudget, deps.cancellations.Report))
	api.HandleFunc("GET /api/v1/admin/stay-reports", deps.cancellations.Reports)
	api.HandleFunc("GET /api/v1/admin/bans", deps.bans.List)
	api.HandleFunc("POST /api/v1/admin/bans", deps.bans.Ban)
	api.HandleFunc("POST /api/v1/admin/bans/{ban_id}/lift", deps.bans.Lift)
	api.HandleFunc("POST /api/v1/admin/bookings/{booking_id}/cancellation", deps.cancellations.TeamCancel)
	api.HandleFunc("GET /api/v1/admin/listings", deps.cancellations.AdminListings)
	api.HandleFunc("GET /api/v1/admin/listings/popular", deps.cancellations.PopularListings)
	api.HandleFunc("POST /api/v1/admin/listings/{listing_id}/pause", deps.cancellations.PauseListing)
	api.HandleFunc("DELETE /api/v1/admin/listings/{listing_id}/pause", deps.cancellations.UnpauseListing)
	api.HandleFunc("POST /api/v1/admin/stay-reports/{booking_id}/decision", deps.cancellations.Resolve)
	api.Handle("POST /api/v1/reports", perAccountFunc(userReportBudget, deps.reports.File))
	api.HandleFunc("GET /api/v1/admin/user-reports", deps.reports.List)
	api.HandleFunc("POST /api/v1/admin/user-reports/{report_id}/decision", deps.reports.Resolve)
	api.Handle("POST /api/v1/feedback", perAccountFunc(feedbackBudget, deps.feedback.Send))
	api.HandleFunc("GET /api/v1/admin/feedback", deps.feedback.List)
	api.HandleFunc("GET /api/v1/admin/feedback/{feedback_id}/screenshot", deps.feedback.Screenshot)
	api.HandleFunc("POST /api/v1/admin/feedback/{feedback_id}/resolve", deps.feedback.Resolve)
	if deps.timeSkip != nil {
		api.Handle("GET /api/v1/test/bookings/{booking_id}/time-skip", testskip.OnlyTesters(deps.skipTesters, deps.timeSkip.Stages))
		api.Handle("POST /api/v1/test/bookings/{booking_id}/time-skip", testskip.OnlyTesters(deps.skipTesters, deps.timeSkip.Skip))
	}
	if deps.idSkip != nil {
		api.Handle("GET /api/v1/test/verification/skip", testskip.OnlyTesters(deps.skipTesters, deps.idSkip.Available))
		api.Handle("POST /api/v1/test/verification/skip", testskip.OnlyTesters(deps.skipTesters, deps.idSkip.Skip))
	}
	api.HandleFunc("GET /api/v1/email/preferences", deps.inbox.EmailPreferences)
	api.HandleFunc("PUT /api/v1/email/preferences", deps.inbox.SaveEmailPreferences)
	api.Handle("POST /api/v1/email/interests", perAccount(interestBudget, http.HandlerFunc(deps.inbox.RecordInterest)))
	api.HandleFunc("GET /api/v1/notifications", deps.inbox.List)
	api.HandleFunc("POST /api/v1/notifications/read", deps.inbox.MarkAllRead)
	api.HandleFunc("POST /api/v1/notifications/{notification_id}/read", deps.inbox.MarkRead)
	api.Handle("POST /api/v1/bookings", perAccount(bookingRequestBudget, limitAgentBookings(deps.agentService, deps.compliance.RequireAdult(http.HandlerFunc(deps.bookings.CreateBooking)))))
	api.HandleFunc("GET /api/v1/bookings", deps.bookings.ListMyBookings)
	api.HandleFunc("GET /api/v1/bookings/{booking_id}", deps.bookings.GetBooking)
	api.HandleFunc("POST /api/v1/bookings/{booking_id}/cancel", deps.bookings.CancelBooking)
	api.HandleFunc("GET /api/v1/hosting/booking-requests", deps.bookings.ListHostRequests)
	api.HandleFunc("GET /api/v1/hosting/bookings", deps.bookings.ListHostBookings)
	api.HandleFunc("GET /api/v1/hosting/listings", deps.listings.ListHostListings)
	api.HandleFunc("POST /api/v1/hosting/bookings/{booking_id}/approve", deps.bookings.ApproveBooking)
	api.HandleFunc("POST /api/v1/hosting/bookings/{booking_id}/decline", deps.bookings.DeclineBooking)
	api.HandleFunc("GET /api/v1/conversations", deps.messages.ListConversations)
	api.Handle("POST /api/v1/conversations", perAccount(conversationBudget, deps.compliance.RequireAdult(http.HandlerFunc(deps.messages.OpenConversation))))
	api.HandleFunc("GET /api/v1/conversations/{conversation_id}", deps.messages.GetConversation)
	api.HandleFunc("DELETE /api/v1/conversations/{conversation_id}", deps.messages.DeleteConversation)
	api.HandleFunc("PUT /api/v1/conversations/{conversation_id}/pin", deps.messages.PinConversation)
	api.HandleFunc("GET /api/v1/conversations/{conversation_id}/messages", deps.messages.ListMessages)
	api.Handle("POST /api/v1/conversations/{conversation_id}/messages", perAccountFunc(messageBudget, deps.messages.SendMessage))
	api.HandleFunc("POST /api/v1/conversations/{conversation_id}/read", deps.messages.MarkRead)
	api.HandleFunc("POST /api/v1/conversations/{conversation_id}/typing", deps.messages.Typing)
	api.HandleFunc("DELETE /api/v1/conversations/{conversation_id}/messages/{message_id}", deps.messages.DeleteMessage)
	api.HandleFunc("POST /api/v1/conversations/{conversation_id}/messages/{message_id}/reactions", deps.messages.ReactToMessage)
	api.HandleFunc("GET /api/v1/profile", deps.profiles.GetOwnProfile)
	api.HandleFunc("GET /api/v1/profile/banner", deps.profiles.GetBanner)
	if deps.accountDeletion != nil {
		api.HandleFunc("GET /api/v1/account/deletion", deps.accountDeletion.Preview)
		api.HandleFunc("DELETE /api/v1/account", deps.accountDeletion.Delete)
	}
	api.Handle("POST /api/v1/profile/banner/upload", perAccountFunc(photoUploadBudget, deps.profiles.RequestUpload))
	api.HandleFunc("PUT /api/v1/profile/banner", deps.profiles.SaveBanner)
	api.HandleFunc("DELETE /api/v1/profile/banner", deps.profiles.RemoveBanner)
	api.HandleFunc("GET /api/v1/verification/status", deps.verification.GetStatus)
	deps.mountWishlists(api)
	mux.Handle("/api/v1/", deps.authenticate(limitAccountWrites(api)))
}

func (deps routeDeps) mountWishlists(api *http.ServeMux) {
	if deps.wishlists == nil {
		return
	}
	api.HandleFunc("GET /api/v1/wishlists", deps.wishlists.List)
	api.Handle("POST /api/v1/wishlists/import", perAccountFunc(wishlistImportBudget, deps.wishlists.Import))
	api.HandleFunc("PUT /api/v1/wishlists/{wishlist_id}", deps.wishlists.Save)
	api.HandleFunc("PATCH /api/v1/wishlists/{wishlist_id}", deps.wishlists.Rename)
	api.HandleFunc("DELETE /api/v1/wishlists/{wishlist_id}", deps.wishlists.Delete)
	api.HandleFunc("PUT /api/v1/wishlists/{wishlist_id}/listings/{listing_id}", deps.wishlists.AddStay)
	api.HandleFunc("DELETE /api/v1/wishlists/{wishlist_id}/listings/{listing_id}", deps.wishlists.RemoveStay)
	api.HandleFunc("DELETE /api/v1/wishlists/listings/{listing_id}", deps.wishlists.RemoveEverywhere)
}

const preflightCacheSeconds = 600

func withMiddleware(next http.Handler, origins []string) http.Handler {
	limited := middleware.RateLimit(middleware.DefaultRateLimiterConfig())(next)
	corsHandler := cors.Handler(cors.Options{
		AllowedOrigins: origins,
		AllowedMethods: []string{
			"GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS",
		},
		AllowedHeaders: []string{
			"Authorization", "Content-Type",
		},
		AllowCredentials: false,
		MaxAge:           preflightCacheSeconds,
	})(limited)

	return middleware.Recover(
		middleware.SecurityHeaders(
			middleware.RequireHTTPS(middleware.Compress(corsHandler)),
		),
	)
}
