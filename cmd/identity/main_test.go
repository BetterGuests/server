package main

import "testing"

func TestFaceComparisonIsOffUnlessExplicitlyTurnedOn(t *testing.T) {
	for raw, want := range map[string]bool{"": false, " ": false, "false": false, "off": false, "0": false, "true": true, "TRUE": true, "on": true, "1": true} {
		got, err := faceMatchEnabled(raw)
		if err != nil || got != want {
			t.Errorf("%q: got %t, %v", raw, got, err)
		}
	}
	if enabled, err := faceMatchEnabled("ture"); err == nil || enabled {
		t.Errorf("a misspelled value must stop the service, got %t, %v", enabled, err)
	}
}
