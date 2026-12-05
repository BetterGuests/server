package manualid_test

import (
	"context"
	"errors"
	"os"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/manualid"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofs"
	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type noEmails struct{}

func (noEmails) VerifiedEmail(context.Context, uuid.UUID) (string, error) { return "", nil }

func TestAManualCheckIsSeenAndPassedOnlyByTheTeam(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Second)
	t.Cleanup(cancel)
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(pool.Close)
	superuser, err := pgx.Connect(ctx, os.Getenv("TEST_SUPERUSER_DATABASE_URL"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = superuser.Close(context.Background()) })

	guest, other, admin := dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool)
	if _, err := superuser.Exec(ctx, `INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, admin, admin.String()+"@example.test"); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = superuser.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, admin)
	})

	store := manualid.NewPostgresStore(pool)
	passes := verification.NewPostgresVerificationStore(pool)
	service := manualid.NewService(store, passes, proofs.NewProofService(proofs.NewPostgresProofStore(pool), nil), noEmails{})

	if err := service.Ask(ctx, guest, "NH"); err != nil {
		t.Fatal(err)
	}
	if err := service.Ask(ctx, guest, "NH"); err != nil {
		t.Fatalf("asking twice: %v", err)
	}

	if seen, err := store.Open(ctx, other); err != nil || len(seen) != 0 {
		t.Fatalf("row security let another member see a request: %+v %v", seen, err)
	}
	if err := store.MarkVerified(ctx, guest, guest, time.Now()); !errors.Is(err, manualid.ErrNotFound) {
		t.Fatalf("row security let a guest verify themselves: %v", err)
	}

	open, err := service.Open(ctx, admin)
	if err != nil {
		t.Fatal(err)
	}
	found := false
	for _, request := range open {
		found = found || (request.AccountID == guest && request.Issuer == "NH")
	}
	if !found {
		t.Fatalf("team did not see the request: %+v", open)
	}

	if _, passed, err := passes.LatestCompleted(ctx, guest); err != nil || passed {
		t.Fatalf("guest passed before the call: %v %v", passed, err)
	}
	if err := service.Verify(ctx, admin, guest); err != nil {
		t.Fatal(err)
	}
	if _, passed, err := passes.LatestCompleted(ctx, guest); err != nil || !passed {
		t.Fatalf("guest not passed after the call: %v %v", passed, err)
	}
	var reference string
	if err := superuser.QueryRow(ctx,
		`SELECT persona_inquiry_id FROM app.identity_verifications WHERE account_id = $1`, guest).Scan(&reference); err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(reference, manualid.PassPrefix) {
		t.Fatalf("pass reference %q", reference)
	}
	if err := service.Verify(ctx, admin, guest); !errors.Is(err, manualid.ErrNotFound) {
		t.Fatalf("verified twice: %v", err)
	}
}
