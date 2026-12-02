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

func TestTheSelfieIsOffInEveryStateWhateverTheEnvironmentSays(t *testing.T) {
	if selfieCheckAllowed {
		t.Fatal("the selfie comparison is off by decision (30 Nov 2026); turning it on needs a lawyer's sign-off and an update to docs/identity/FACE_MATCH_REGIONS.md")
	}
}
