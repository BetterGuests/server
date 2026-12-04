package agentapi

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func rpc(t *testing.T, s *Server, auth, body string) string {
	t.Helper()
	req := httptest.NewRequest("POST", "/mcp", strings.NewReader(body))
	if auth != "" {
		req.Header.Set("Authorization", auth)
	}
	rec := httptest.NewRecorder()
	s.ServeHTTP(rec, req)
	return rec.Body.String()
}

func TestToolsListAndBookRequiresConfirmation(t *testing.T) {
	s := New()
	var hit string
	s.SetUpstream(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		hit = r.Method + " " + r.URL.RequestURI() + " auth=" + r.Header.Get("Authorization")
		w.Write([]byte(`{"ok":true}`))
	}))
	if out := rpc(t, s, "", `{"jsonrpc":"2.0","id":1,"method":"tools/list"}`); !strings.Contains(out, "book_stay") {
		t.Fatalf("tools/list: %s", out)
	}
	id := "123e4567-e89b-12d3-a456-426614174000"
	out := rpc(t, s, "Bearer t", `{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"book_stay","arguments":{"listing_id":"`+id+`","check_in":"2026-12-10","check_out":"2026-12-12","expected_total_cents":20000}}}`)
	if hit != "" || !strings.Contains(out, "Not booked") {
		t.Fatalf("booked without confirmation: hit=%q out=%s", hit, out)
	}
	rpc(t, s, "Bearer t", `{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"book_stay","arguments":{"guest_confirmed":true,"listing_id":"`+id+`","check_in":"2026-12-10","check_out":"2026-12-12","expected_total_cents":20000}}}`)
	if hit != "POST /api/v1/bookings auth=Bearer t" {
		t.Fatalf("upstream: %q", hit)
	}
}

func TestListingIDCannotEscapePath(t *testing.T) {
	s := New()
	s.SetUpstream(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Fatal("reached upstream") }))
	out := rpc(t, s, "", `{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_listing","arguments":{"listing_id":"../admin"}}}`)
	if !strings.Contains(out, "isError\":true") {
		t.Fatalf("got %s", out)
	}
}
