package facematch_test

import (
	"context"
	"errors"
	"io/fs"
	"math"
	"os"
	"sync"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/BetterGuests/BetterGuests-Server/internal/facematch"
	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type bucket struct{ objects sync.Map }

func (store *bucket) Write(_ context.Context, key, _ string, data []byte) error {
	store.objects.Store(key, append([]byte(nil), data...))
	return nil
}

func (store *bucket) Read(_ context.Context, key string, _ int64) ([]byte, error) {
	data, ok := store.objects.Load(key)
	if !ok {
		return nil, errors.New("no such object")
	}
	return append([]byte(nil), data.([]byte)...), nil
}

func (store *bucket) Remove(_ context.Context, key string) error {
	store.objects.Delete(key)
	return nil
}

type unreadable struct{}

func (unreadable) ReadLicense(context.Context, []byte) (identity.LicenseFacts, error) {
	return identity.LicenseFacts{}, identity.ErrUnreadable
}

func (unreadable) ReadPassport(context.Context, []byte) (identity.PassportFacts, error) {
	return identity.PassportFacts{}, identity.ErrUnreadable
}

func TestARealComparisonReachesTheReviewerThroughTheService(t *testing.T) {
	appURL, superURL := os.Getenv("TEST_DATABASE_URL"), os.Getenv("TEST_SUPERUSER_DATABASE_URL")
	if appURL == "" || superURL == "" {
		t.Skip("set TEST_DATABASE_URL and TEST_SUPERUSER_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 60*time.Second)
	defer cancel()
	directory := os.Getenv("IDENTITY_FACE_MODEL_DIR")
	if directory == "" {
		directory = "models"
	}
	matcher, err := facematch.Load(ctx, directory)
	if errors.Is(err, fs.ErrNotExist) && os.Getenv("FACEMATCH_REQUIRE_MODELS") != "1" {
		t.Skip("face models are not present; run go run ./cmd/facemodels")
	}
	if err != nil {
		t.Fatal(err)
	}
	pool, err := pgxpool.New(ctx, appURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()
	admin, err := pgx.Connect(ctx, superURL)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = admin.Close(context.Background()) }()
	guest, reviewer := uuid.New(), uuid.New()
	dbtest.SignUp(t, ctx, pool, guest, reviewer)
	if _, err := admin.Exec(ctx, `INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)`, reviewer, reviewer.String()+"@team.test"); err != nil {
		t.Fatal(err)
	}
	defer func() {
		_, _ = admin.Exec(context.Background(), `DELETE FROM app.admin_accounts WHERE account_id = $1`, reviewer)
	}()

	service := identity.NewService(identity.NewPostgresStore(pool), &bucket{}, unreadable{}).WithFaceComparer(matcher, []string{"CA"})
	started, err := service.Start(ctx, guest, true, identity.BiometricPolicyVersion, "CA")
	if err != nil {
		t.Fatal(err)
	}
	for side, file := range map[identity.Side]string{identity.SidePassport: "testdata/drawn_a.png", identity.SideSelfie: "testdata/drawn_b.png"} {
		photo, err := os.ReadFile(file)
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err := service.Upload(ctx, guest, started.Session.ID, identity.Passport, side, photo); err != nil {
			t.Fatalf("%s: %v", side, err)
		}
	}
	submitted, err := service.Submit(ctx, guest, started.Session.ID)
	if err != nil || submitted.State != identity.StateManualReview {
		t.Fatalf("submit: %+v, %v", submitted, err)
	}
	item, err := service.ReviewItem(ctx, reviewer, started.Session.ID)
	if err != nil || item.FaceMatch == nil || item.FaceMatch.Score == nil {
		t.Fatalf("review: %+v, %v", item.FaceMatch, err)
	}
	if item.FaceMatch.Status != identity.FaceCompared || math.Abs(*item.FaceMatch.Score-0.873) > 0.02 {
		t.Errorf("status %s, score %.3f", item.FaceMatch.Status, *item.FaceMatch.Score)
	}
}
