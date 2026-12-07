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
	list, err := s.Connections(ctx, account)
	if err != nil || len(list) != 1 || list[0].Name != "Claude" {
		t.Fatalf("connections: %+v, %v", list, err)
	}
	if list[0].LastUsedAt == nil {
		t.Fatal("last use not recorded after the token was used")
	}
	second, err := s.Refresh(ctx, client.ID, tokens.RefreshToken)
	if err != nil {
		t.Fatal(err)
	}
	// Replaying the old refresh token ends the whole connection.
	if _, err := s.Refresh(ctx, client.ID, tokens.RefreshToken); err == nil {
		t.Fatal("refresh token reused")
	}
	if _, err := s.AccountForToken(ctx, second.AccessToken); err == nil {
		t.Fatal("access token survived a replay")
	}
	if list, _ := s.Connections(ctx, account); len(list) != 0 {
		t.Fatalf("revoked connection still listed: %+v", list)
	}

	// Disconnect from the account page.
	code, _ = s.Approve(ctx, account, req)
	again, err := s.ExchangeCode(ctx, client.ID, code, req.RedirectURI, verifier)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Disconnect(ctx, account, client.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := s.AccountForToken(ctx, again.AccessToken); err == nil {
		t.Fatal("token works after disconnect")
	}

	unused, err := s.Approve(ctx, account, req)
	if err != nil {
		t.Fatal(err)
	}
	if err := s.Disconnect(ctx, account, client.ID); err != nil {
		t.Fatal(err)
	}
	if _, err := s.ExchangeCode(ctx, client.ID, unused, req.RedirectURI, verifier); err == nil {
		t.Fatal("a code issued before disconnect still connects the app")
	}
}
