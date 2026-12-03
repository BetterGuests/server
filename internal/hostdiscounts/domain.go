package hostdiscounts

import (
	"context"
	"errors"

	"github.com/BetterGuests/BetterGuests-Server/internal/guesttier"
	"github.com/google/uuid"
)

const MaxPercent = 20

var (
	ErrInvalidTiers   = errors.New("send each of the four guest tiers exactly once: new, good, great and top")
	ErrInvalidPercent = errors.New("each discount must be a whole number from 0 to 20 percent")
)

var OrderedTiers = []guesttier.Tier{guesttier.New, guesttier.Good, guesttier.Great, guesttier.Top}

var DefaultPercents = map[guesttier.Tier]int{
	guesttier.New:   0,
	guesttier.Good:  5,
	guesttier.Great: 10,
	guesttier.Top:   15,
}

var tierLabels = map[guesttier.Tier]string{
	guesttier.New:   "New guests",
	guesttier.Good:  "Good guests",
	guesttier.Great: "Great guests",
	guesttier.Top:   "Top guests",
}

type TierSetting struct {
	Tier    string `json:"tier"`
	Label   string `json:"label"`
	Percent int    `json:"percent"`
}

type Settings struct {
	Tiers      []TierSetting `json:"tiers"`
	MaxPercent int           `json:"max_percent"`
}

type TierChange struct {
	Tier    string `json:"tier"`
	Percent int    `json:"percent"`
}

type Store interface {
	Percents(ctx context.Context, actingUserID, hostID uuid.UUID) (map[guesttier.Tier]int, error)
	Replace(ctx context.Context, hostID uuid.UUID, percents map[guesttier.Tier]int) error
	ListingHost(ctx context.Context, actingUserID, listingID uuid.UUID) (uuid.UUID, bool, error)
	PublishedHosts(ctx context.Context, actingUserID uuid.UUID) (map[uuid.UUID]uuid.UUID, error)
}

type TierResolver interface {
	TierOf(ctx context.Context, guestID uuid.UUID) (guesttier.Tier, error)
}

type Manager interface {
	Tiers(ctx context.Context, hostID uuid.UUID) (Settings, error)
	SetTiers(ctx context.Context, hostID uuid.UUID, changes []TierChange) (Settings, error)
	ListingPercents(ctx context.Context, guestID uuid.UUID) (map[uuid.UUID]int, error)
}
