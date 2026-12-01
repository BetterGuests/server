package main

import "testing"

func TestGuestVerificationSwitch(t *testing.T) {
	for value, want := range map[string]bool{"": false, "id_always": false, " Progressive ": true, "progressive": true} {
		got, err := progressiveVerification(func(string) string { return value })
		if err != nil || got != want {
			t.Errorf("%q: got %v, %v; want %v", value, got, err, want)
		}
	}
	// A typo stops the server instead of silently changing the booking rule.
	for _, bad := range []string{"on", "true", "progresive", "off"} {
		if _, err := progressiveVerification(func(string) string { return bad }); err == nil {
			t.Errorf("%q accepted", bad)
		}
	}
}
