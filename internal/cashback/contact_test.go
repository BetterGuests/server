package cashback

import (
	"testing"

	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/BetterGuests/BetterGuests-Server/internal/contactinfo"
)

func TestTheStandardChoresPassTheContactCheck(t *testing.T) {
	for _, group := range chores.DefaultPlan() {
		for _, chore := range group.Chores {
			if contactinfo.Found(chore.Label) || contactinfo.Found(chore.Note) || contactinfo.Found(chores.HintFor(chore)) {
				t.Errorf("chore %q is blocked", chore.Label)
			}
		}
	}
}
