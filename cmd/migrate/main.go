package main

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"log/slog"
	"os"
	"os/signal"
	"syscall"

	"github.com/BetterGuests/BetterGuests-Server/db/migrations"
	"github.com/BetterGuests/BetterGuests-Server/internal/deployment"
	"github.com/BetterGuests/BetterGuests-Server/internal/logging"
	_ "github.com/jackc/pgx/v5/stdlib"
	"github.com/pressly/goose/v3"
)

var (
	errUsage                       = errors.New("usage: migrate <up|status|version>")
	errMissingDatabaseURL          = errors.New("MIGRATION_DATABASE_URL is required")
	errMissingExpectedRole         = errors.New("DB_EXPECTED_ROLE is required")
	errMissingExpectedMigratorRole = errors.New("DB_EXPECTED_MIGRATOR_ROLE is required")
)

func main() {
	logging.Configure()

	if err := run(); err != nil {
		slog.Error("Migration command failed", "error", err)
		os.Exit(1)
	}
}

func run() error {
	if len(os.Args) != 2 {
		return errUsage
	}
	command := os.Args[1]
	if command != "up" && command != "status" && command != "version" {
		return fmt.Errorf("unsupported migration command %q", command)
	}

	databaseURL := os.Getenv("MIGRATION_DATABASE_URL")
	if databaseURL == "" {
		return errMissingDatabaseURL
	}
	expectedRole := os.Getenv("DB_EXPECTED_ROLE")
	if expectedRole == "" {
		return errMissingExpectedRole
	}
	expectedMigratorRole := os.Getenv("DB_EXPECTED_MIGRATOR_ROLE")
	if expectedMigratorRole == "" {
		return errMissingExpectedMigratorRole
	}

	if command == "up" {
		if err := deployment.AllowMigration(os.Getenv, databaseURL); err != nil {
			return err
		}
	}

	database, err := sql.Open("pgx", databaseURL)
	if err != nil {
		return errors.New("MIGRATION_DATABASE_URL is invalid")
	}
	defer database.Close()

	ctx, stop := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stop()

	if err := database.PingContext(ctx); err != nil {
		return fmt.Errorf("connect to migration database: %w", err)
	}

	var role string
	if err := database.QueryRowContext(ctx, "SELECT current_user::text").Scan(&role); err != nil {
		return fmt.Errorf("verify migration role: %w", err)
	}
	if role != expectedMigratorRole {
		return fmt.Errorf("refusing migrations: expected role %q, got %q", expectedMigratorRole, role)
	}

	renderedDir, err := migrations.Rendered(expectedRole, expectedMigratorRole)
	if err != nil {
		return fmt.Errorf("render migrations: %w", err)
	}
	defer os.RemoveAll(renderedDir)

	goose.SetBaseFS(os.DirFS(renderedDir))
	goose.SetTableName("app.goose_db_version")
	if err := goose.SetDialect("postgres"); err != nil {
		return fmt.Errorf("configure migrations: %w", err)
	}

	switch command {
	case "up":
		return goose.UpContext(ctx, database, ".")
	case "status":
		return goose.StatusContext(ctx, database, ".")
	case "version":
		version, err := goose.GetDBVersionContext(ctx, database)
		if err != nil {
			return err
		}
		fmt.Println(version)
		return nil
	default:
		panic("validated command was not handled")
	}
}
