package clerkrelink

import (
	"context"
	"errors"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/internal/accounts"
	clerk "github.com/clerk/clerk-sdk-go/v2"
	"github.com/clerk/clerk-sdk-go/v2/user"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

var ErrNotDatabaseAdmin = errors.New("connect as the database admin: row security hides accounts from this role")

type PostgresRelinkStore struct{ DB *pgxpool.Pool }

func NewPostgresRelinkStore(pool *pgxpool.Pool) *PostgresRelinkStore {
	return &PostgresRelinkStore{DB: pool}
}

func (store *PostgresRelinkStore) Accounts(ctx context.Context, links []Link) ([]StoredAccount, error) {
	if err := store.requireDatabaseAdmin(ctx); err != nil {
		return nil, err
	}
	accountIDs, _, current := columns(links)
	rows, err := store.DB.Query(ctx,
		`SELECT id, COALESCE(clerk_user_id, '') AS clerk_user_id FROM app.accounts
		 WHERE id = ANY($1) OR clerk_user_id = ANY($2)`,
		accountIDs, current,
	)
	if err != nil {
		return nil, fmt.Errorf("query accounts: %w", err)
	}
	found, err := pgx.CollectRows(rows, pgx.RowToStructByPos[StoredAccount])
	if err != nil {
		return nil, fmt.Errorf("read accounts: %w", err)
	}
	return found, nil
}

func (store *PostgresRelinkStore) Relink(ctx context.Context, links []Link) (int, error) {
	if err := store.requireDatabaseAdmin(ctx); err != nil {
		return 0, err
	}
	accountIDs, original, current := columns(links)
	tag, err := store.DB.Exec(ctx,
		`UPDATE app.accounts AS account SET clerk_user_id = moved.current
		 FROM unnest($1::uuid[], $2::text[], $3::text[]) AS moved(id, original, current)
		 WHERE account.id = moved.id AND account.clerk_user_id = moved.original`,
		accountIDs, original, current,
	)
	if err != nil {
		return 0, fmt.Errorf("update clerk user ids: %w", err)
	}
	return int(tag.RowsAffected()), nil
}

func (store *PostgresRelinkStore) requireDatabaseAdmin(ctx context.Context) error {
	var bypasses bool
	if err := store.DB.QueryRow(ctx,
		`SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user`,
	).Scan(&bypasses); err != nil {
		return fmt.Errorf("check database role: %w", err)
	}
	if !bypasses {
		return ErrNotDatabaseAdmin
	}
	return nil
}

func columns(links []Link) (accountIDs []uuid.UUID, original, current []string) {
	for _, link := range links {
		accountIDs = append(accountIDs, accounts.DeterministicID(link.OriginalClerkUserID))
		original = append(original, link.OriginalClerkUserID)
		current = append(current, link.ClerkUserID)
	}
	return accountIDs, original, current
}

type ClerkDirectory struct{ users *user.Client }

func NewClerkDirectory(secretKey string) (*ClerkDirectory, error) {
	if secretKey == "" {
		return nil, errors.New("clerk secret key is required")
	}
	config := &clerk.ClientConfig{BackendConfig: clerk.BackendConfig{Key: &secretKey}}
	return &ClerkDirectory{users: user.NewClient(config)}, nil
}

func (directory *ClerkDirectory) MovedUsers(ctx context.Context) ([]Link, error) {
	var links []Link
	ordering := "+created_at"
	limit := int64(clerkPageSize)
	for offset := int64(0); ; offset += limit {
		pageOffset := offset
		page, err := directory.users.List(ctx, &user.ListParams{
			ListParams: clerk.ListParams{Limit: &limit, Offset: &pageOffset},
			OrderBy:    &ordering,
		})
		if err != nil {
			return nil, fmt.Errorf("list clerk users: %w", err)
		}
		for _, found := range page.Users {
			if found.ExternalID != nil && *found.ExternalID != "" && *found.ExternalID != found.ID {
				links = append(links, Link{OriginalClerkUserID: *found.ExternalID, ClerkUserID: found.ID})
			}
		}
		if len(page.Users) < clerkPageSize {
			return links, nil
		}
	}
}
