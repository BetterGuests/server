package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"log/slog"
	"os"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/clerkrelink"
	"github.com/BetterGuests/BetterGuests-Server/internal/logging"
	"github.com/jackc/pgx/v5/pgxpool"
)

const runTimeout = 5 * time.Minute

func main() {
	logging.Configure()
	if err := run(); err != nil {
		slog.Error("Relink Clerk accounts failed", "error", err)
		os.Exit(1)
	}
}

func run() error {
	apply := flag.Bool("apply", false, "write the changes instead of only listing them")
	flag.Parse()

	databaseURL := os.Getenv("RELINK_DATABASE_URL")
	if databaseURL == "" {
		return errors.New("RELINK_DATABASE_URL is required")
	}
	directory, err := clerkrelink.NewClerkDirectory(os.Getenv("CLERK_SECRET_KEY"))
	if err != nil {
		return fmt.Errorf("CLERK_SECRET_KEY: %w", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), runTimeout)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		return errors.New("RELINK_DATABASE_URL is invalid")
	}
	defer pool.Close()

	service := clerkrelink.NewRelinkService(directory, clerkrelink.NewPostgresRelinkStore(pool))
	action := service.Preview
	if *apply {
		action = service.Apply
	}
	report, err := action(ctx)
	if err != nil {
		return err
	}
	for _, link := range report.Blocked {
		slog.Warn("Blocked, fix by hand", "original", link.OriginalClerkUserID, "current", link.ClerkUserID)
	}
	slog.Info("Relink Clerk accounts",
		"applied", *apply,
		"ready", len(report.Ready),
		"changed", report.Changed,
		"already_linked", len(report.Done),
		"no_account", len(report.NoAccount),
		"blocked", len(report.Blocked),
	)
	return nil
}
