package main

import (
	"os/exec"
	"slices"
	"strings"
	"testing"
)

func TestTheMainAPINeverLinksFaceComparison(t *testing.T) {
	const faceComparison = "github.com/BetterGuests/BetterGuests-Server/internal/facematch"
	linkedInto := func(target string) bool {
		output, err := exec.Command("go", "list", "-deps", target).Output()
		if err != nil {
			t.Fatalf("list %s: %v", target, err)
		}
		return slices.Contains(strings.Fields(string(output)), faceComparison)
	}
	if linkedInto(".") {
		t.Error("the main API imports face comparison; it belongs only in the identity service")
	}
	if !linkedInto("./cmd/identity") {
		t.Error("the identity service no longer imports face comparison, so this check proves nothing")
	}
}
