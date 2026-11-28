package verification

import (
	"context"
	"errors"
	"os"
	"slices"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestPersonaFollowUpQueries(t *testing.T) {
	databaseURL := os.Getenv("TEST_DATABASE_URL")
	if databaseURL == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 20*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, databaseURL)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()

	store := NewPostgresVerificationStore(pool)
	accountID := dbtest.SignedUpAccount(t, ctx, pool)
	now := time.Now().UTC().Truncate(time.Second)
	create := func(age time.Duration) string {
		inquiry := "inq_" + uuid.NewString()
		at := now.Add(-age)
		if err := store.Create(ctx, Verification{ID: uuid.New(), AccountID: accountID, PersonaInquiryID: inquiry, Status: StatusCreated, CreatedAt: at, UpdatedAt: at}); err != nil {
			t.Fatal(err)
		}
		return inquiry
	}
	justStarted, waiting, abandoned := create(time.Minute), create(time.Hour), create(8*24*time.Hour)
	held := create(10 * 24 * time.Hour)
	if err := store.ApplyStatus(ctx, accountID, held, StatusNeedsReview, now); err != nil {
		t.Fatal(err)
	}

	listed := func() []string {
		items, err := store.InquiriesToRecheck(ctx, 200)
		if err != nil {
			t.Fatal(err)
		}
		var ids []string
		for _, item := range items {
			if item.AccountID == accountID {
				ids = append(ids, item.InquiryID)
			}
		}
		return ids
	}

	t.Run("only settled long enough and recent enough checks are rechecked", func(t *testing.T) {
		ids := listed()
		if !slices.Contains(ids, waiting) || !slices.Contains(ids, held) || slices.Contains(ids, justStarted) || slices.Contains(ids, abandoned) {
			t.Fatalf("ids = %v", ids)
		}
	})

	t.Run("a rechecked inquiry waits before the next one", func(t *testing.T) {
		if err := store.MarkRechecked(ctx, waiting); err != nil {
			t.Fatal(err)
		}
		if slices.Contains(listed(), waiting) {
			t.Fatal("listed again too soon")
		}
	})

	t.Run("starts are counted since a time", func(t *testing.T) {
		started, err := store.StartedSince(ctx, accountID, now.Add(-24*time.Hour))
		if err != nil || started != 2 {
			t.Fatalf("started = %d err = %v", started, err)
		}
	})

	t.Run("only the team sees checks Persona holds", func(t *testing.T) {
		if _, err := store.PersonaHeldChecks(ctx, accountID, 10); !errors.Is(err, ErrNotAdmin) {
			t.Fatalf("err = %v", err)
		}
	})

	t.Run("a nameless pass is held and stored with its reason", func(t *testing.T) {
		completion := Completion{AccountID: accountID, InquiryID: justStarted, OccurredAt: now.Add(time.Second), Unreadable: true}
		reasons, err := store.Complete(ctx, completion, func(history History) []ReviewReason { return judgeCompletion(completion, history) })
		if err != nil || !slices.Contains(reasons, ReasonIDUnreadable) {
			t.Fatalf("reasons = %v err = %v", reasons, err)
		}
		completed, err := store.HasCompleted(ctx, accountID)
		if err != nil || completed {
			t.Fatalf("completed = %v err = %v", completed, err)
		}
	})
}
