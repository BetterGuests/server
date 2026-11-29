package feedback_test

import (
	"bytes"
	"context"
	"errors"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/feedback"
	"github.com/BetterGuests/BetterGuests-Server/internal/proofs"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestFeedbackIsSavedForAdminsOnlyAndClosesOnce(t *testing.T) {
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

	sender, admin := dbtest.SignedUpAccount(t, ctx, pool), dbtest.SignedUpAccount(t, ctx, pool)
	if _, err := superuser.Exec(ctx, `INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, admin, admin.String()+"@example.test"); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_, _ = superuser.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, admin)
	})
	store := feedback.NewPostgresFeedbackStore(pool)
	service := feedback.NewFeedbackService(store, proofs.NewProofService(proofs.NewPostgresProofStore(pool), nil))

	image := []byte("\x89PNG\r\n\x1a\nrest")
	receipt, err := service.Send(ctx, sender, feedback.Submission{
		Kind: feedback.KindBug, Step: feedback.StepCheckout, Message: "Photos stuck.",
		Platform: feedback.PlatformIOS, Screenshot: image,
	})
	if err != nil {
		t.Fatal(err)
	}

	seenBySender, err := store.List(ctx, sender, true, 10)
	if err != nil || len(seenBySender) != 0 {
		t.Fatalf("row security let a sender read feedback: %+v %v", seenBySender, err)
	}

	items, err := service.List(ctx, admin, true)
	if err != nil {
		t.Fatal(err)
	}
	if !contains(items, receipt.ID) {
		t.Fatalf("admin cannot see %s in %+v", receipt.ID, items)
	}
	screenshot, err := service.Screenshot(ctx, admin, receipt.ID)
	if err != nil || screenshot.ContentType != "image/png" || !bytes.Equal(screenshot.Data, image) {
		t.Fatalf("screenshot = %+v %v", screenshot, err)
	}
	if err := service.Resolve(ctx, admin, receipt.ID); err != nil {
		t.Fatal(err)
	}
	if err := service.Resolve(ctx, admin, receipt.ID); !errors.Is(err, feedback.ErrFeedbackNotFound) {
		t.Fatalf("closed twice: %v", err)
	}
	closed, err := service.List(ctx, admin, false)
	if err != nil || !contains(closed, receipt.ID) {
		t.Fatalf("closed list = %+v %v", closed, err)
	}
}

func contains(items []feedback.Item, id uuid.UUID) bool {
	for _, item := range items {
		if item.ID == id {
			return true
		}
	}
	return false
}
