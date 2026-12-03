// Command identity runs the identity-verification service: the native ID
// check's sessions, document intake and processing, review decisions and
// document deletion. It's deployed as its own Railway service with no public
// domain; only the main API calls it. See docs/identity/RAILWAY_DEPLOYMENT.md.
package main

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/http"
	"os"
	"os/signal"
	"strconv"
	"strings"
	"syscall"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/internal/facematch"
	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/BetterGuests/BetterGuests-Server/internal/logging"
	"github.com/BetterGuests/BetterGuests-Server/internal/objectstore"
)

const (
	defaultPort       = "8090"
	startupWait       = 60 * time.Second
	shutdownWait      = 20 * time.Second
	maxReviewLimitDay = 90
)

func main() {
	logging.Configure()
	if err := run(); err != nil {
		slog.Error("Identity service failed", "error", err)
		os.Exit(1)
	}
}

// prefixed reads IDENTITY_<NAME>, so the document bucket's credentials are
// separate from the listing-photo bucket's.
func prefixed(name string) string { return os.Getenv("IDENTITY_" + name) }

func reviewLimit() (time.Duration, error) {
	raw := strings.TrimSpace(os.Getenv("IDENTITY_REVIEW_LIMIT_DAYS"))
	if raw == "" {
		return identity.DefaultReviewLimit, nil
	}
	days, err := strconv.Atoi(raw)
	if err != nil || days < 1 || days > maxReviewLimitDay {
		return 0, fmt.Errorf("IDENTITY_REVIEW_LIMIT_DAYS must be 1-%d", maxReviewLimitDay)
	}
	return time.Duration(days) * 24 * time.Hour, nil
}

func auditRetention() (time.Duration, error) {
	raw := strings.TrimSpace(os.Getenv("IDENTITY_AUDIT_RETENTION_DAYS"))
	if raw == "" {
		return identity.DefaultAuditRetention, nil
	}
	days, err := strconv.Atoi(raw)
	if err != nil || days < 365 || days > 3650 {
		return 0, fmt.Errorf("IDENTITY_AUDIT_RETENTION_DAYS must be 365-3650")
	}
	return time.Duration(days) * 24 * time.Hour, nil
}

// selfieCheckAllowed: the optional selfie comparison is off in every state,
// Arizona included (decision of 30 Nov 2026). While this is false,
// IDENTITY_FACE_MATCH=true is ignored and everyone gets the ID-only check.
// Turning it on takes a code change and a lawyer's sign-off; see
// docs/identity/FACE_MATCH_REGIONS.md.
const selfieCheckAllowed = false

func faceMatchEnabled(raw string) (bool, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "", "false", "0", "no", "off":
		return false, nil
	case "true", "1", "yes", "on":
		return true, nil
	}
	return false, errors.New("IDENTITY_FACE_MATCH must be true or false")
}

func autoApproveEnabled(raw string) (bool, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "", "true", "1", "yes", "on":
		return true, nil
	case "false", "0", "no", "off":
		return false, nil
	}
	return false, errors.New("IDENTITY_AUTO_APPROVE must be on or off")
}

func run() error {
	secret := []byte(os.Getenv("IDENTITY_SERVICE_SECRET"))
	verifier, err := identity.NewVerifier(secret)
	if err != nil {
		return err
	}
	limit, err := reviewLimit()
	if err != nil {
		return err
	}
	auditKeep, err := auditRetention()
	if err != nil {
		return err
	}
	autoApprove, err := autoApproveEnabled(os.Getenv("IDENTITY_AUTO_APPROVE"))
	if err != nil {
		return err
	}
	compareFaces, err := faceMatchEnabled(os.Getenv("IDENTITY_FACE_MATCH"))
	if err != nil {
		return err
	}
	if compareFaces && !selfieCheckAllowed {
		slog.Warn("IDENTITY_FACE_MATCH is ignored: the selfie comparison is off in every state; see docs/identity/FACE_MATCH_REGIONS.md")
		compareFaces = false
	}
	var faceStates []string
	if compareFaces {
		if faceStates, err = identity.OfferedFaceStates(os.Getenv("IDENTITY_FACE_MATCH_BLOCKED_STATES")); err != nil {
			return err
		}
	}
	storageConfig, enabled, err := objectstore.ConfigFromLookup(prefixed)
	if err != nil {
		return fmt.Errorf("document bucket: %w", err)
	}
	if !enabled {
		return errors.New("IDENTITY_S3_ENDPOINT, IDENTITY_S3_BUCKET, IDENTITY_S3_ACCESS_KEY_ID and IDENTITY_S3_SECRET_ACCESS_KEY are required")
	}
	if storageConfig.Bucket == os.Getenv("S3_BUCKET") {
		return errors.New("IDENTITY_S3_BUCKET must be a separate private bucket, not the listing-photo bucket")
	}
	objects, err := objectstore.NewS3Store(storageConfig)
	if err != nil {
		return err
	}

	config, err := db.ConfigFromEnv()
	if err != nil {
		return fmt.Errorf("database config: %w", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), startupWait)
	defer cancel()
	pool, err := db.OpenWithRetry(ctx, config)
	if err != nil {
		return fmt.Errorf("database connection: %w", err)
	}
	defer pool.Close()

	store := identity.NewPostgresStore(pool)
	verifier.WithNonceStore(store)
	service := identity.NewService(store, objects, identity.NewDocumentReader()).WithAutoApprove(autoApprove)
	slog.Info("ID check automatic approval", "on", autoApprove)
	if compareFaces {
		matcher, err := facematch.Load(ctx, os.Getenv("IDENTITY_FACE_MODEL_DIR"))
		if err != nil {
			return fmt.Errorf("face comparison: %w", err)
		}
		service.WithFaceComparer(matcher, faceStates)
		slog.Info("Face comparison is on", "states_offered", len(faceStates))
	}
	handler := identity.NewHTTPHandler(service, verifier, func(ctx context.Context) error { return pool.Ping(ctx) })

	port := strings.TrimSpace(os.Getenv("PORT"))
	if port == "" {
		port = defaultPort
	}
	server := &http.Server{
		Addr:              ":" + port,
		Handler:           handler.Routes(),
		ReadHeaderTimeout: 5 * time.Second,
		ReadTimeout:       30 * time.Second,
		WriteTimeout:      120 * time.Second,
		IdleTimeout:       60 * time.Second,
		MaxHeaderBytes:    16 << 10,
	}

	runCtx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	worker := identity.NewWorker(store, objects, limit).WithAuditRetention(auditKeep)
	service.WithCleanup(worker.Wake)
	go worker.Run(runCtx)

	failed := make(chan error, 1)
	go func() {
		slog.Info("Identity service listening", "port", port)
		if err := server.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
			failed <- err
		}
	}()
	select {
	case err := <-failed:
		return err
	case <-runCtx.Done():
	}
	shutdownCtx, cancelShutdown := context.WithTimeout(context.Background(), shutdownWait)
	defer cancelShutdown()
	return server.Shutdown(shutdownCtx)
}
