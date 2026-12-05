package agentoauth

import (
	"context"
	"os"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db/dbtest"
	"github.com/jackc/pgx/v5/pgxpool"
)

func TestPostgresFlowSingleUseAndRefreshRotation(t *testing.T) {
	url := os.Getenv("TEST_DATABASE_URL")
	if url == "" {
		t.Skip("set TEST_DATABASE_URL through go run ./cmd/dev test")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	pool, err := pgxpool.New(ctx, url)
	if err != nil {
		t.Fatal(err)
	}
	defer pool.Close()

	s := NewService(NewPostgresStore(pool))
	account := dbtest.SignedUpAccount(t, ctx, pool)
	client, err := s.RegisterClient(ctx, "Claude", []string{"https://claude.ai/api/mcp/auth_callback"})
	if err != nil {
		t.Fatal(err)
	}
	req := AuthorizeRequest{ClientID: client.ID, RedirectURI: client.RedirectURIs[0], CodeChallenge: challenge(),
		CodeChallengeMethod: "S256", ResponseType: "code"}
	code, err := s.Approve(ctx, account, req)
	if err != nil {
		t.Fatal(err)
	}
	tokens, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier)
	if err != nil {
		t.Fatal(err)
	}
	if got, err := s.AccountForToken(ctx, tokens.AccessToken); err != nil || got != account {
		t.Fatalf("access token -> %v, %v", got, err)
	}
	if _, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier); err == nil {
		t.Fatal("code reused")
	}
	if _, err := s.Refresh(ctx, client.ID, tokens.RefreshToken); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Refresh(ctx, client.ID, tokens.RefreshToken); err == nil {
		t.Fatal("refresh token reused")
	}
}
