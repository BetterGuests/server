// Package agentapi exposes BetterGuests search, quoting and booking to AI
// agents (ChatGPT, Claude, any MCP client) over MCP's Streamable HTTP
// transport. Tools call the existing REST API in-process and forward the
// caller's Authorization header, so every rule (adult check, rate budgets,
// price lock, host approval) applies to agents exactly as to the apps.
package agentapi

import (
	"bytes"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"sync/atomic"
)

const protocolVersion = "2025-06-18"

type request struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id,omitempty"`
	Method  string          `json:"method"`
	Params  json.RawMessage `json:"params,omitempty"`
}

type rpcError struct {
	Code    int    `json:"code"`
	Message string `json:"message"`
}

type response struct {
	JSONRPC string          `json:"jsonrpc"`
	ID      json.RawMessage `json:"id"`
	Result  any             `json:"result,omitempty"`
	Error   *rpcError       `json:"error,omitempty"`
}

// Server is an http.Handler speaking MCP. Upstream must be set before use.
type Server struct {
	upstream atomic.Pointer[http.Handler]
}

func New() *Server { return &Server{} }

// SetUpstream sets the REST API handler tools call into.
func (s *Server) SetUpstream(h http.Handler) { s.upstream.Store(&h) }

func (s *Server) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost {
		w.Header().Set("Allow", "POST")
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
		return
	}
	var req request
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20)).Decode(&req); err != nil {
		write(w, response{JSONRPC: "2.0", ID: json.RawMessage("null"), Error: &rpcError{-32700, "parse error"}})
		return
	}
	if len(req.ID) == 0 { // notification
		w.WriteHeader(http.StatusAccepted)
		return
	}
	resp := response{JSONRPC: "2.0", ID: req.ID}
	switch req.Method {
	case "initialize":
		resp.Result = map[string]any{
			"protocolVersion": protocolVersion,
			"capabilities":    map[string]any{"tools": map[string]any{}},
			"serverInfo":      map[string]any{"name": "betterguests", "version": "1.0.0"},
			"instructions": "Find and book stays. Always call get_quote and show the guest the exact total " +
				"before book_stay, and only book after the guest explicitly agrees. Bookings may need host approval.",
		}
	case "ping":
		resp.Result = map[string]any{}
	case "tools/list":
		resp.Result = map[string]any{"tools": tools}
	case "tools/call":
		resp.Result = s.call(r, req.Params)
	default:
		resp.Error = &rpcError{-32601, "method not found"}
	}
	write(w, resp)
}

func write(w http.ResponseWriter, v any) {
	w.Header().Set("Content-Type", "application/json")
	_ = json.NewEncoder(w).Encode(v)
}

func toolText(text string, isError bool) map[string]any {
	return map[string]any{
		"content": []map[string]any{{"type": "text", "text": text}},
		"isError": isError,
	}
}

func (s *Server) call(r *http.Request, raw json.RawMessage) map[string]any {
	var p struct {
		Name      string          `json:"name"`
		Arguments json.RawMessage `json:"arguments"`
	}
	if err := json.Unmarshal(raw, &p); err != nil {
		return toolText("invalid tool call", true)
	}
	var a args
	if len(p.Arguments) > 0 {
		if err := json.Unmarshal(p.Arguments, &a); err != nil {
			return toolText("invalid arguments", true)
		}
	}
	method, path, query, body, errMsg := route(p.Name, a)
	if errMsg != "" {
		return toolText(errMsg, true)
	}
	up := s.upstream.Load()
	if up == nil {
		return toolText("service unavailable", true)
	}
	target := path
	if len(query) > 0 {
		target += "?" + query.Encode()
	}
	var reader io.Reader
	if body != nil {
		b, _ := json.Marshal(body)
		reader = bytes.NewReader(b)
	}
	inner := httptest.NewRequest(method, target, reader).WithContext(r.Context())
	if auth := r.Header.Get("Authorization"); auth != "" {
		inner.Header.Set("Authorization", auth)
	}
	if body != nil {
		inner.Header.Set("Content-Type", "application/json")
	}
	rec := httptest.NewRecorder()
	(*up).ServeHTTP(rec, inner)
	out := rec.Body.String()
	switch {
	case rec.Code == http.StatusUnauthorized:
		return toolText("The guest is not signed in to BetterGuests. Ask them to connect their account, then retry.", true)
	case rec.Code >= 400:
		return toolText(out, true)
	}
	return toolText(out, false)
}

type args struct {
	Query      string `json:"query"`
	ListingID  string `json:"listing_id"`
	BookingID  string `json:"booking_id"`
	CheckIn    string `json:"check_in"`
	CheckOut   string `json:"check_out"`
	Guests     int    `json:"guests"`
	TotalCents *int   `json:"expected_total_cents"`
	Confirmed  bool   `json:"guest_confirmed"`
}

func route(name string, a args) (method, path string, q url.Values, body any, errMsg string) {
	q = url.Values{}
	switch name {
	case "search_stays":
		q.Set("q", a.Query)
		setIf(q, "check_in", a.CheckIn)
		setIf(q, "check_out", a.CheckOut)
		if a.Guests > 0 {
			q.Set("guests", itoa(a.Guests))
		}
		return "GET", "/api/v1/listings/search", q, nil, ""
	case "get_listing":
		if !validID(a.ListingID) {
			return "", "", nil, nil, "listing_id is required"
		}
		return "GET", "/api/v1/listings/" + a.ListingID, q, nil, ""
	case "get_quote":
		if !validID(a.ListingID) || a.CheckIn == "" || a.CheckOut == "" {
			return "", "", nil, nil, "listing_id, check_in and check_out are required"
		}
		q.Set("starts_on", a.CheckIn)
		q.Set("ends_on", a.CheckOut)
		return "GET", "/api/v1/listings/" + a.ListingID + "/quote", q, nil, ""
	case "book_stay":
		if !a.Confirmed {
			return "", "", nil, nil, "Not booked. Show the guest the quote total and ask them to confirm, then call again with guest_confirmed=true."
		}
		if !validID(a.ListingID) || a.CheckIn == "" || a.CheckOut == "" || a.TotalCents == nil {
			return "", "", nil, nil, "listing_id, check_in, check_out and expected_total_cents (from get_quote total_cents) are required"
		}
		return "POST", "/api/v1/bookings", q, map[string]any{
			"listing_id": a.ListingID, "starts_on": a.CheckIn, "ends_on": a.CheckOut,
			"expected_total_cents": *a.TotalCents,
		}, ""
	case "get_booking":
		if !validID(a.BookingID) {
			return "", "", nil, nil, "booking_id is required"
		}
		return "GET", "/api/v1/bookings/" + a.BookingID, q, nil, ""
	case "list_my_bookings":
		return "GET", "/api/v1/bookings", q, nil, ""
	}
	return "", "", nil, nil, "unknown tool"
}

func setIf(q url.Values, k, v string) {
	if v != "" {
		q.Set(k, v)
	}
}

func itoa(n int) string { b, _ := json.Marshal(n); return string(b) }

// validID keeps tool input from steering the path (no slashes, dots, queries).
func validID(s string) bool {
	if len(s) != 36 {
		return false
	}
	for _, c := range s {
		if !(c == '-' || c >= '0' && c <= '9' || c >= 'a' && c <= 'f' || c >= 'A' && c <= 'F') {
			return false
		}
	}
	return true
}
