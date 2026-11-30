package payments

import (
	"sync"
	"sync/atomic"
	"testing"
	"time"

	"github.com/google/uuid"
)

func TestOneCheckoutRunsAtATimeForABooking(t *testing.T) {
	var turns checkoutTurns
	key := checkoutKey{guestID: uuid.New(), bookingID: uuid.New()}
	var running, most atomic.Int32
	var group sync.WaitGroup
	for range 8 {
		group.Add(1)
		go func() {
			defer group.Done()
			done := turns.wait(key)
			defer done()
			if now := running.Add(1); now > most.Load() {
				most.Store(now)
			}
			time.Sleep(time.Millisecond)
			running.Add(-1)
		}()
	}
	group.Wait()
	if most.Load() != 1 {
		t.Fatalf("expected one at a time, saw %d together", most.Load())
	}
	if len(turns.open) != 0 {
		t.Fatalf("expected finished turns to be forgotten, %d left", len(turns.open))
	}
}
