package main

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestAgentTokensCannotBookAroundTheTool(t *testing.T) {
	reached := false
	handler := limitAgentBookings(agentService{}, http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached = true }))
	request := httptest.NewRequest(http.MethodPost, "/api/v1/bookings", nil)
	request.Header.Set("Authorization", "Bearer bgat_example")
	recorder := httptest.NewRecorder()
	handler.ServeHTTP(recorder, request)
	if reached || recorder.Code != http.StatusForbidden {
		t.Fatalf("reached=%v status=%d", reached, recorder.Code)
	}
}

func TestPeopleBookWithoutTheAgentRules(t *testing.T) {
	reached := 0
	handler := limitAgentBookings(agentService{}, http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached++ }))
	for range agentBookingBudget.RequestsPerWindow + 1 {
		request := httptest.NewRequest(http.MethodPost, "/api/v1/bookings", nil)
		request.Header.Set("Authorization", "Bearer person-session")
		handler.ServeHTTP(httptest.NewRecorder(), request)
	}
	if reached != agentBookingBudget.RequestsPerWindow+1 {
		t.Fatalf("reached %d times", reached)
	}
}

func TestAgentServiceCanBookOnlyWithItsSecret(t *testing.T) {
	service := agentService{secret: "fedcba9876543210fedcba9876543210"}
	for given, want := range map[string]int{"": http.StatusForbidden, "wrong": http.StatusForbidden, service.secret: http.StatusOK} {
		handler := limitAgentBookings(service, http.HandlerFunc(func(http.ResponseWriter, *http.Request) {}))
		request := httptest.NewRequest(http.MethodPost, "/api/v1/bookings", nil)
		request.Header.Set("Authorization", "Bearer bgat_example")
		request.Header.Set(agentServiceSecretHeader, given)
		recorder := httptest.NewRecorder()
		handler.ServeHTTP(recorder, request)
		if recorder.Code != want {
			t.Errorf("secret %q: status %d, want %d", given, recorder.Code, want)
		}
	}
}

func TestAgentServiceNeedsASecret(t *testing.T) {
	settings := map[string]string{"AGENT_SERVICE_URL": "http://agent.railway.internal:8080"}
	if _, err := buildAgentService(func(name string) string { return settings[name] }); err == nil {
		t.Fatal("started without AGENT_SERVICE_SECRET")
	}
	service, err := buildAgentService(func(string) string { return "" })
	if err != nil || service.proxy != nil {
		t.Fatalf("off by default: %v", err)
	}
}
