package main

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestAgentTokensCannotBookAroundTheTool(t *testing.T) {
	reached := false
	handler := limitAgentBookings(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached = true }))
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
	handler := limitAgentBookings(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { reached++ }))
	for range agentBookingBudget.RequestsPerWindow + 1 {
		request := httptest.NewRequest(http.MethodPost, "/api/v1/bookings", nil)
		request.Header.Set("Authorization", "Bearer person-session")
		handler.ServeHTTP(httptest.NewRecorder(), request)
	}
	if reached != agentBookingBudget.RequestsPerWindow+1 {
		t.Fatalf("reached %d times", reached)
	}
}
