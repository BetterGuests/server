package agentoauth

import (
	"context"
	"errors"
	"fmt"
	"time"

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
	_, err := s.DB.Exec(ctx, `INSERT INTO app.oauth_codes (code_hash, client_id, account_id, redirect_uri, code_challenge, expires_at)
		VALUES ($1, $2, $3, $4, $5, $6)`, c.Hash, c.ClientID, c.AccountID, c.RedirectURI, c.CodeChallenge, c.ExpiresAt)
	if err != nil {
		return fmt.Errorf("insert oauth code: %w", err)
	}
	return nil
}

func (s *PostgresStore) ConsumeCode(ctx context.Context, hash string, now time.Time) (CodeRecord, error) {
	var c CodeRecord
	err := s.DB.QueryRow(ctx, `UPDATE app.oauth_codes SET used_at = $2
		WHERE code_hash = $1 AND used_at IS NULL AND expires_at > $2
		RETURNING code_hash, client_id, account_id, redirect_uri, code_challenge, expires_at`, hash, now).
		Scan(&c.Hash, &c.ClientID, &c.AccountID, &c.RedirectURI, &c.CodeChallenge, &c.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return CodeRecord{}, ErrNotFound
	}
	if err != nil {
		return CodeRecord{}, fmt.Errorf("consume oauth code: %w", err)
	}
	return c, nil
}

func (s *PostgresStore) SaveToken(ctx context.Context, t TokenRecord) error {
	_, err := s.DB.Exec(ctx, `INSERT INTO app.oauth_tokens (token_hash, kind, client_id, account_id, expires_at)
		VALUES ($1, $2, $3, $4, $5)`, t.Hash, t.Kind, t.ClientID, t.AccountID, t.ExpiresAt)
	if err != nil {
		return fmt.Errorf("insert oauth token: %w", err)
	}
	return nil
}

func (s *PostgresStore) Token(ctx context.Context, hash string, now time.Time) (TokenRecord, error) {
	var t TokenRecord
	err := s.DB.QueryRow(ctx, `SELECT token_hash, kind, client_id, account_id, expires_at FROM app.oauth_tokens
		WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > $2`, hash, now).
		Scan(&t.Hash, &t.Kind, &t.ClientID, &t.AccountID, &t.ExpiresAt)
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
		RETURNING token_hash, kind, client_id, account_id, expires_at`, hash, now).
		Scan(&t.Hash, &t.Kind, &t.ClientID, &t.AccountID, &t.ExpiresAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return TokenRecord{}, ErrNotFound
	}
	if err != nil {
		return TokenRecord{}, fmt.Errorf("consume oauth refresh token: %w", err)
	}
	return t, nil
}
