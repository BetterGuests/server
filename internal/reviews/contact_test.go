package reviews

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestOnlyTheHostsReviewIsCheckedForContactDetails(t *testing.T) {
	store := completedStay(time.Now().Add(-time.Hour))
	request := input(store)
	request.Comment = "Great stay, text 865-555-1234"

	if _, err := NewReviewService(store).CreateReview(context.Background(), store.booking.HostID, request); !errors.Is(err, ErrInvalidReview) {
		t.Fatalf("host error = %v, want %v", err, ErrInvalidReview)
	}
	if len(store.inserted) != 0 {
		t.Fatal("the blocked review was stored")
	}
	if _, err := NewReviewService(store).CreateReview(context.Background(), store.booking.GuestID, request); err != nil {
		t.Fatalf("guest error = %v", err)
	}
}
