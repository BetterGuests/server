package main

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestOpenAIChallengeIsServedOnlyWhenSet(t *testing.T) {
	for token, want := range map[string]int{"": http.StatusNotFound, "abc123": http.StatusOK} {
		mux := http.NewServeMux()
		mountOpenAIChallenge(mux, token)
		recorder := httptest.NewRecorder()
		mux.ServeHTTP(recorder, httptest.NewRequest(http.MethodGet, "/.well-known/openai-apps-challenge", nil))
		if recorder.Code != want || (want == http.StatusOK && recorder.Body.String() != token) {
			t.Errorf("token %q: status %d body %q", token, recorder.Code, recorder.Body.String())
		}
	}
}
