package payments

import (
	"sync"

	"github.com/google/uuid"
)

type checkoutKey struct {
	guestID   uuid.UUID
	bookingID uuid.UUID
}

type turn struct {
	sync.Mutex
	waiting int
}

type checkoutTurns struct {
	mu   sync.Mutex
	open map[checkoutKey]*turn
}

func (turns *checkoutTurns) wait(key checkoutKey) (done func()) {
	turns.mu.Lock()
	if turns.open == nil {
		turns.open = map[checkoutKey]*turn{}
	}
	current := turns.open[key]
	if current == nil {
		current = &turn{}
		turns.open[key] = current
	}
	current.waiting++
	turns.mu.Unlock()

	current.Lock()
	return func() {
		current.Unlock()
		turns.mu.Lock()
		defer turns.mu.Unlock()
		current.waiting--
		if current.waiting == 0 {
			delete(turns.open, key)
		}
	}
}
