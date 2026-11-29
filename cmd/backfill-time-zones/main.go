package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/timezones"
	"github.com/jackc/pgx/v5/pgxpool"
)

const runTimeout = 5 * time.Minute

func main() {
	apply := flag.Bool("apply", false, "write the new time zones instead of only listing them")
	flag.Parse()
	if err := run(*apply, os.Stdout); err != nil {
		fmt.Fprintln(os.Stderr, "backfill failed:", err)
		os.Exit(1)
	}
}

func run(apply bool, out io.Writer) error {
	databaseURL := os.Getenv("TIME_ZONE_DATABASE_URL")
	if databaseURL == "" {
		return errors.New("TIME_ZONE_DATABASE_URL is required")
	}
	locator, err := timezones.NewTimeZoneService()
	if err != nil {
		return err
	}
	ctx, cancel := context.WithTimeout(context.Background(), runTimeout)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		return errors.New("TIME_ZONE_DATABASE_URL is invalid")
	}
	defer pool.Close()

	service := timezones.NewTimeZoneBackfillService(locator, timezones.NewPostgresTimeZoneStore(pool))
	backfill, mode := service.Preview, "PREVIEW, nothing was written"
	if apply {
		backfill, mode = service.Apply, "APPLIED"
	}
	report, err := backfill(ctx)
	if err != nil {
		return err
	}
	printReport(out, mode, report)
	return nil
}

func printReport(out io.Writer, mode string, report timezones.BackfillReport) {
	fmt.Fprintln(out, mode)
	fmt.Fprintln(out, "listings on the default zone:", report.Checked)
	printMoves(out, "no arrival guide, moved by -apply:", report.Ready)
	printMoves(out, "arrival guide saved, ask the host:", report.HostMustCheck)
	fmt.Fprintln(out, "outside the supported zones:", len(report.Unsupported))
	for _, listing := range report.Unsupported {
		fmt.Fprintf(out, "  %s  %s %s\n", listing.ID, listing.City, listing.Region)
	}
	fmt.Fprintln(out, "changed:", len(report.Changed))
}

func printMoves(out io.Writer, heading string, moves []timezones.Move) {
	fmt.Fprintln(out, heading, len(moves))
	for _, move := range moves {
		fmt.Fprintf(out, "  %s  %s %s -> %s  open bookings: %d\n", move.ID, move.City, move.Region, move.Zone, move.OpenBookings)
	}
}
