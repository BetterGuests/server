package clerkrelink

import (
	"context"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	"github.com/google/uuid"
)

type RelinkService struct {
	directory Directory
	store     Store
}

func NewRelinkService(directory Directory, store Store) *RelinkService {
	return &RelinkService{directory: directory, store: store}
}

func (service *RelinkService) Preview(ctx context.Context) (Report, error) {
	links, err := service.directory.MovedUsers(ctx)
	if err != nil {
		return Report{}, fmt.Errorf("list moved users: %w", err)
	}
	stored, err := service.store.Accounts(ctx, links)
	if err != nil {
		return Report{}, fmt.Errorf("read accounts: %w", err)
	}
	return sortLinks(links, stored), nil
}

func (service *RelinkService) Apply(ctx context.Context) (Report, error) {
	report, err := service.Preview(ctx)
	if err != nil || len(report.Ready) == 0 {
		return report, err
	}
	report.Changed, err = service.store.Relink(ctx, report.Ready)
	if err != nil {
		return report, fmt.Errorf("relink accounts: %w", err)
	}
	return report, nil
}

func sortLinks(links []Link, stored []StoredAccount) Report {
	clerkIDByAccount := make(map[uuid.UUID]string, len(stored))
	takenClerkIDs := make(map[string]bool, len(stored))
	for _, account := range stored {
		clerkIDByAccount[account.ID] = account.ClerkUserID
		takenClerkIDs[account.ClerkUserID] = true
	}
	var report Report
	for _, link := range links {
		clerkID, found := clerkIDByAccount[accounts.DeterministicID(link.OriginalClerkUserID)]
		switch {
		case found && clerkID == link.ClerkUserID:
			report.Done = append(report.Done, link)
		case takenClerkIDs[link.ClerkUserID] || (found && clerkID != link.OriginalClerkUserID):
			report.Blocked = append(report.Blocked, link)
		case !found:
			report.NoAccount = append(report.NoAccount, link)
		default:
			report.Ready = append(report.Ready, link)
		}
	}
	return report
}
