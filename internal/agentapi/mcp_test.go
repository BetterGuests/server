package agentapi

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

const listing = "123e4567-e89b-12d3-a456-426614174000"

func newServer(hits *[]string) *Server {
	s := New("https://api.example/.well-known/oauth-protected-resource", []byte("k"))
	s.SetUpstream(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		*hits = append(*hits, r.Method+" "+r.URL.Path+" auth="+r.Header.Get("Authorization"))
		w.Write([]byte(`{"total_cents":20000}`))
	}))
	return s
}

func rpc(s *Server, auth, body string) *httptest.ResponseRecorder {
	req := httptest.NewRequest("POST", "/mcp", strings.NewReader(body))
	if auth != "" {
		req.Header.Set("Authorization", auth)
	}
	rec := httptest.NewRecorder()
	s.ServeHTTP(rec, req)
	return rec
}

func call(s *Server, auth, tool, arguments string) *httptest.ResponseRecorder {
	return rpc(s, auth, `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"`+tool+`","arguments":`+arguments+`}}`)
}

func quoteToken(t *testing.T, s *Server, auth string) string {
	t.Helper()
	rec := call(s, auth, "get_quote", `{"listing_id":"`+listing+`","check_in":"2026-12-10","check_out":"2026-12-12"}`)
	var out struct {
		Result struct{ Content []struct{ Text string } }
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &out); err != nil {
		t.Fatal(err)
	}
	var quote map[string]any
	if err := json.Unmarshal([]byte(out.Result.Content[0].Text), &quote); err != nil {
		t.Fatal(err)
	}
	token, _ := quote["confirmation_token"].(string)
	if token == "" {
		t.Fatalf("no confirmation_token in %v", quote)
	}
	return token
}

func book(s *Server, auth, token string, total int, confirmed bool) string {
	args, _ := json.Marshal(map[string]any{
		"listing_id": listing, "check_in": "2026-12-10", "check_out": "2026-12-12",
		"expected_total_cents": total, "confirmation_token": token, "guest_confirmed": confirmed,
	})
	return call(s, auth, "book_stay", string(args)).Body.String()
}

func TestBookingNeedsConfirmedQuoteForThisGuest(t *testing.T) {
	var hits []string
	s := newServer(&hits)
	token := quoteToken(t, s, "Bearer a")
	hits = nil

	for name, out := range map[string]string{
		"not confirmed":   book(s, "Bearer a", token, 20000, false),
		"forged token":    book(s, "Bearer a", "9999999999.deadbeef", 20000, true),
		"changed price":   book(s, "Bearer a", token, 100, true),
		"different guest": book(s, "Bearer b", token, 20000, true),
		"no token":        book(s, "Bearer a", "", 20000, true),
	} {
		if !strings.Contains(out, "Not booked") {
			t.Errorf("%s: booked anyway: %s", name, out)
		}
	}
	if len(hits) != 0 {
		t.Fatalf("reached upstream: %v", hits)
	}
	if out := book(s, "Bearer a", token, 20000, true); strings.Contains(out, "Not booked") {
		t.Fatalf("valid booking refused: %s", out)
	}
	if len(hits) != 1 || hits[0] != "POST /api/v1/bookings auth=Bearer a" {
		t.Fatalf("hits: %v", hits)
	}
}

func TestExpiredQuoteIsRefused(t *testing.T) {
	var hits []string
	s := newServer(&hits)
	token := quoteToken(t, s, "Bearer a")
	s.now = func() time.Time { return time.Now().Add(confirmationTTL + time.Minute) }
	if out := book(s, "Bearer a", token, 20000, true); !strings.Contains(out, "expired") {
		t.Fatalf("got %s", out)
	}
}

func TestSignInRequiredReturns401WithMetadata(t *testing.T) {
	var hits []string
	s := newServer(&hits)
	rec := call(s, "", "list_my_bookings", `{}`)
	if rec.Code != 401 || !strings.Contains(rec.Header().Get("WWW-Authenticate"), "oauth-protected-resource") {
		t.Fatalf("code=%d header=%q", rec.Code, rec.Header().Get("WWW-Authenticate"))
	}
	if len(hits) != 0 {
		t.Fatal("reached upstream")
	}
	if rec := call(s, "", "search_stays", `{"query":"Lisbon"}`); rec.Code != 200 {
		t.Fatalf("public search needs no sign-in, got %d", rec.Code)
	}
}

func TestListingIDCannotEscapePath(t *testing.T) {
	var hits []string
	s := newServer(&hits)
	out := call(s, "", "get_listing", `{"listing_id":"../admin"}`).Body.String()
	if !strings.Contains(out, `"isError":true`) || len(hits) != 0 {
		t.Fatalf("got %s hits=%v", out, hits)
	}
}
