package main

import (
	"net/http"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/BetterGuests/BetterGuests-Server/internal/agentapi"
	"github.com/BetterGuests/BetterGuests-Server/internal/auth"
	"github.com/BetterGuests/BetterGuests-Server/internal/middleware"
)

const day = 24 * time.Hour

var (
	accountWritesBudget  = middleware.RateLimiterConfig{RequestsPerWindow: 120, Window: time.Minute}
	listingCreateBudget  = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: day}
	calendarSyncBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 30, Window: time.Hour}
	interestBudget       = middleware.RateLimiterConfig{RequestsPerWindow: 60, Window: time.Hour}
	pmsSignInBudget      = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
	pmsPreviewBudget     = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
	pmsImportBudget      = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	listingPublishBudget = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: day}
	photoUploadBudget    = middleware.RateLimiterConfig{RequestsPerWindow: 200, Window: time.Hour}
	proofUploadBudget    = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	// destinationBudget caps searches per address: each unknown place can cost a
	// geocoder call. People typing get suggestions, which never call out.
	destinationBudget = middleware.RateLimiterConfig{RequestsPerWindow: 120, Window: time.Minute}
	// destinationCeiling caps place lookups across every address together, so many
	// addresses cannot run up the geocoder bill.
	destinationCeiling   = middleware.RateLimiterConfig{RequestsPerWindow: 3000, Window: time.Minute}
	bookingRequestBudget = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	conversationBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
	messageBudget        = middleware.RateLimiterConfig{RequestsPerWindow: 30, Window: time.Minute}
	reviewBudget         = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
	stayReportBudget     = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	userReportBudget     = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	feedbackBudget       = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	idSessionBudget      = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: time.Hour}
	idClaimBudget        = middleware.RateLimiterConfig{RequestsPerWindow: 10, Window: 15 * time.Minute}
	idUploadBudget       = middleware.RateLimiterConfig{RequestsPerWindow: 60, Window: time.Hour}
	idReviewBudget       = middleware.RateLimiterConfig{RequestsPerWindow: 600, Window: time.Hour}
	waitlistJoinBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 5, Window: time.Hour}
	searchAssistBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 30, Window: time.Hour}
	searchAssistCeiling  = middleware.RateLimiterConfig{RequestsPerWindow: 2000, Window: day}
	oauthRegisterBudget  = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
	oauthTokenBudget     = middleware.RateLimiterConfig{RequestsPerWindow: 120, Window: time.Minute}
	oauthConsentBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 30, Window: time.Hour}
	agentCallBudget      = middleware.RateLimiterConfig{RequestsPerWindow: 300, Window: time.Minute}
	agentBookingBudget   = middleware.RateLimiterConfig{RequestsPerWindow: 5, Window: day}
	wishlistImportBudget = middleware.RateLimiterConfig{RequestsPerWindow: 20, Window: time.Hour}
)

func accountOrIP(r *http.Request) string {
	if accountID, ok := accounts.UserID(r.Context()); ok {
		return "account:" + accountID.String()
	}
	return "ip:" + middleware.ClientIP(r)
}

func perAccount(budget middleware.RateLimiterConfig, next http.Handler) http.Handler {
	return middleware.RateLimitBy(budget, accountOrIP)(next)
}

func perAccountFunc(budget middleware.RateLimiterConfig, next http.HandlerFunc) http.Handler {
	return perAccount(budget, next)
}

func limitAgentBookings(service agentService, next http.Handler) http.Handler {
	limited := perAccount(agentBookingBudget, next)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch {
		case !auth.IsAgentToken(r.Header.Get("Authorization")):
			next.ServeHTTP(w, r)
		case !agentapi.FromTool(r.Context()) && !service.sent(r):
			http.Error(w, "agents book with the book_stay tool", http.StatusForbidden)
		default:
			limited.ServeHTTP(w, r)
		}
	})
}

func limitSearchAssist(next http.HandlerFunc) http.Handler {
	everyone := func(*http.Request) string { return "everyone" }
	capped := middleware.RateLimitBy(searchAssistCeiling, everyone)(next)
	return middleware.RateLimit(searchAssistBudget)(capped)
}

func limitAccountWrites(next http.Handler) http.Handler {
	limited := perAccount(accountWritesBudget, next)
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if isReadOnlyMethod(r.Method) {
			next.ServeHTTP(w, r)
			return
		}
		limited.ServeHTTP(w, r)
	})
}

func isReadOnlyMethod(method string) bool {
	return method == http.MethodGet || method == http.MethodHead || method == http.MethodOptions
}

func limitDestinationSearch(next http.HandlerFunc) http.Handler {
	everyone := func(*http.Request) string { return "everyone" }
	capped := middleware.RateLimitBy(destinationCeiling, everyone)(next)
	return middleware.RateLimit(destinationBudget)(capped)
}
