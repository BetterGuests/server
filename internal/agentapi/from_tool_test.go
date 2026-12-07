package agentapi

import (
	"net/http"
	"testing"
)

func TestToolCallsAreMarkedForTheAPI(t *testing.T) {
	marked := false
	s := New("https://api.example.com/.well-known/oauth-protected-resource", []byte("0123456789abcdef0123456789abcdef"))
	s.SetUpstream(http.HandlerFunc(func(_ http.ResponseWriter, r *http.Request) { marked = FromTool(r.Context()) }))
	call(s, "Bearer bgat_example", "list_my_bookings", `{}`)
	if !marked {
		t.Fatal("the API cannot tell this call came from a tool")
	}
}
