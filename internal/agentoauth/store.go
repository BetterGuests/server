package agentoauth

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresStore struct{ DB *pgxpool.Pool }

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore { return &PostgresStore{DB: pool} }

func (s *PostgresStore) CreateClient(ctx context.Context, c Client) error {
	_, err := s.DB.Exec(ctx, `INSERT INTO app.oauth_clients (id, name, redirect_uris) VALUES ($1, $2, $3)`, c.ID, c.Name, c.RedirectURIs)
	if err != nil {
		return fmt.Errorf("insert oauth client: %w", err)
	}
	return nil
}

func (s *PostgresStore) Client(ctx context.Context, id string) (Client, error) {
	var c Client
	err := s.DB.QueryRow(ctx, `SELECT id, name, redirect_uris FROM app.oauth_clients WHERE id = $1`, id).Scan(&c.ID, &c.Name, &c.RedirectURIs)
	if errors.Is(err, pgx.ErrNoRows) {
		return Client{}, ErrNotFound
	}
	if err != nil {
		return Client{}, fmt.Errorf("select oauth client: %w", err)
	}
	return c, nil
}

func (s *PostgresStore) SaveCode(ctx context.Context, c CodeRecord) error {
	_, err := s.DB.Exec(ctx, `INSERT INTO app.oauth_codes (code_hash, client_id, account_id, redirect_uri, code_challenge, family_id, expires_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7)`, c.Hash, c.ClientID, c.AccountID, c.RedirectURI, c.CodeChallenge, c.FamilyID, c.ExpiresAt)
	if err != nil {
		return fmt.Errorf("insert oauth code: %w", err)
	}
	return nil
}

func (s *PostgresStore) ConsumeCode(ctx context.Context, hash string, now time.Time) (CodeRecord, error) {
	var c CodeRecord
	err := s.DB.QueryRow(ctx, `UPDATE app.oauth_codes SET used_at = $2
		WHERE code_hash = $1 AND used_at IS NULL AND expires_at > $2
		RETURNING code_hash, client_id, account_id, redirect_uri, code_challenge, family_id, expires_at`, hash, now).
		Scan(&c.Hash, &c.ClientID, &c.AccountID, &c.RedirectURI, &c.CodeChallenge, &c.FamilyID, &c.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return CodeRecord{}, ErrNotFound
	}
	if err != nil {
		return CodeRecord{}, fmt.Errorf("consume oauth code: %w", err)
	}
	return c, nil
}

func (s *PostgresStore) SaveToken(ctx context.Context, t TokenRecord) error {
	_, err := s.DB.Exec(ctx, `INSERT INTO app.oauth_tokens (token_hash, kind, client_id, account_id, family_id, expires_at)
		VALUES ($1, $2, $3, $4, $5, $6)`, t.Hash, t.Kind, t.ClientID, t.AccountID, t.FamilyID, t.ExpiresAt)
	if err != nil {
		return fmt.Errorf("insert oauth token: %w", err)
	}
	return nil
}

func (s *PostgresStore) Token(ctx context.Context, hash string, now time.Time) (TokenRecord, error) {
	var t TokenRecord
	err := s.DB.QueryRow(ctx, `SELECT token_hash, kind, client_id, account_id, family_id, expires_at FROM app.oauth_tokens
		WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > $2`, hash, now).
		Scan(&t.Hash, &t.Kind, &t.ClientID, &t.AccountID, &t.FamilyID, &t.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return TokenRecord{}, ErrNotFound
	}
	if err != nil {
		return TokenRecord{}, fmt.Errorf("select oauth token: %w", err)
	}
	return t, nil
}

func (s *PostgresStore) ConsumeRefresh(ctx context.Context, hash string, now time.Time) (TokenRecord, error) {
	var t TokenRecord
	err := s.DB.QueryRow(ctx, `UPDATE app.oauth_tokens SET revoked_at = $2
		WHERE token_hash = $1 AND kind = 'refresh' AND revoked_at IS NULL AND expires_at > $2
		RETURNING token_hash, kind, client_id, account_id, family_id, expires_at`, hash, now).
		Scan(&t.Hash, &t.Kind, &t.ClientID, &t.AccountID, &t.FamilyID, &t.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return TokenRecord{}, ErrNotFound
	}
	if err != nil {
		return TokenRecord{}, fmt.Errorf("consume oauth refresh token: %w", err)
	}
	return t, nil
}

func (s *PostgresStore) RevokeFamilyOf(ctx context.Context, hash string, now time.Time) error {
	_, err := s.DB.Exec(ctx, `UPDATE app.oauth_tokens SET revoked_at = $2
		WHERE revoked_at IS NULL AND family_id = (SELECT family_id FROM app.oauth_tokens WHERE token_hash = $1)`, hash, now)
	if err != nil {
		return fmt.Errorf("revoke oauth family: %w", err)
	}
	return nil
}

// Touch writes at most once every five minutes per token.
func (s *PostgresStore) Touch(ctx context.Context, hash string, now time.Time) error {
	_, err := s.DB.Exec(ctx, `UPDATE app.oauth_tokens SET last_used_at = $2::timestamptz
		WHERE token_hash = $1 AND (last_used_at IS NULL OR last_used_at < $2::timestamptz - interval '5 minutes')`, hash, now)
	if err != nil {
		return fmt.Errorf("touch oauth token: %w", err)
	}
	return nil
}

func (s *PostgresStore) Connections(ctx context.Context, accountID uuid.UUID, now time.Time) ([]Connection, error) {
	rows, err := s.DB.Query(ctx, `
		SELECT c.id, c.name, max(t.last_used_at), max(t.expires_at) FILTER (WHERE t.kind = 'refresh')
		FROM app.oauth_tokens t JOIN app.oauth_clients c ON c.id = t.client_id
		WHERE t.account_id = $1 AND t.revoked_at IS NULL
		GROUP BY c.id, c.name
		HAVING bool_or(t.kind = 'refresh' AND t.expires_at > $2)
		ORDER BY max(t.created_at) DESC`, accountID, now)
	if err != nil {
		return nil, fmt.Errorf("list oauth connections: %w", err)
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (Connection, error) {
		var c Connection
		err := row.Scan(&c.ClientID, &c.Name, &c.LastUsedAt, &c.ExpiresAt)
		return c, err
	})
}

func (s *PostgresStore) RevokeClient(ctx context.Context, accountID uuid.UUID, clientID string, now time.Time) error {
	if _, err := s.DB.Exec(ctx, `DELETE FROM app.oauth_codes WHERE account_id = $1 AND client_id = $2`, accountID, clientID); err != nil {
		return fmt.Errorf("revoke oauth codes: %w", err)
	}
	_, err := s.DB.Exec(ctx, `UPDATE app.oauth_tokens SET revoked_at = $3
		WHERE account_id = $1 AND client_id = $2 AND revoked_at IS NULL`, accountID, clientID, now)
	if err != nil {
		return fmt.Errorf("revoke oauth client: %w", err)
	}
	return nil
}

func (s *PostgresStore) DeleteAccount(ctx context.Context, accountID uuid.UUID) error {
	if _, err := s.DB.Exec(ctx, `DELETE FROM app.oauth_tokens WHERE account_id = $1`, accountID); err != nil {
		return fmt.Errorf("delete oauth tokens: %w", err)
	}
	if _, err := s.DB.Exec(ctx, `DELETE FROM app.oauth_codes WHERE account_id = $1`, accountID); err != nil {
		return fmt.Errorf("delete oauth codes: %w", err)
	}
	return nil
}
