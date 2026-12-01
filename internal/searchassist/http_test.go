package searchassist

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

type stubInterpreter struct {
	answer Interpretation
	err    error
}

func (stub stubInterpreter) Interpret(context.Context, Query) (Interpretation, error) {
	return stub.answer, stub.err
}

func TestInterpretEndpoint(t *testing.T) {
	cases := map[string]struct {
		body   string
		stub   stubInterpreter
		status int
		reply  string
	}{
		"answers":        {`{"query":"austin","today":"2026-11-30"}`, stubInterpreter{answer: Interpretation{Place: "Austin"}}, http.StatusOK, `"place":"Austin"`},
		"unknown field":  {`{"query":"austin","user":"1"}`, stubInterpreter{}, http.StatusBadRequest, "invalid JSON"},
		"two values":     {`{"query":"austin"}{}`, stubInterpreter{}, http.StatusBadRequest, "invalid JSON"},
		"too large":      {`{"query":"` + strings.Repeat("a", maxRequestBytes) + `"}`, stubInterpreter{}, http.StatusBadRequest, "invalid JSON"},
		"bad query":      {`{"query":""}`, stubInterpreter{err: ErrInvalidQuery}, http.StatusBadRequest, "300 characters"},
		"not understood": {`{"query":"hm"}`, stubInterpreter{err: ErrNotUnderstood}, http.StatusUnprocessableEntity, "couldn't read"},
		"model is down":  {`{"query":"austin"}`, stubInterpreter{err: fmt.Errorf("%w: secret detail", ErrAssistantFails)}, http.StatusServiceUnavailable, "unavailable"},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			response := httptest.NewRecorder()
			request := httptest.NewRequest(http.MethodPost, "/api/v1/search/interpret", strings.NewReader(test.body))
			NewHTTPHandler(test.stub).Interpret(response, request)
			if response.Code != test.status || !strings.Contains(response.Body.String(), test.reply) {
				t.Fatalf("status = %d, body = %s", response.Code, response.Body)
			}
			if strings.Contains(response.Body.String(), "secret detail") {
				t.Fatal("internal detail reached the guest")
			}
		})
	}
}
