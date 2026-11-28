package listings

import (
	"errors"
	"testing"
)

func TestHostsMayPickListedRulesAndTimes(t *testing.T) {
	rules := []HouseRule{
		{Title: " Quiet hours: 10:00 PM to 8:00 AM "},
		{Title: "Pets allowed"},
		{Title: "Parking: up to 2 cars"},
	}

	if err := validateRules(rules); err != nil {
		t.Fatal(err)
	}
	if rules[0].Title != "Quiet hours: 10:00 PM to 8:00 AM" {
		t.Fatalf("title = %q", rules[0].Title)
	}
}

func TestHostsCannotAskForMoreThanTheListAllows(t *testing.T) {
	refused := map[string][]HouseRule{
		"own wording":             {{Title: "Mop every floor"}},
		"quiet hours too early":   {{Title: "Quiet hours: 6:00 PM to 8:00 AM"}},
		"quiet hours too late":    {{Title: "Quiet hours: 10:00 PM to 11:00 AM"}},
		"too many cars":           {{Title: "Parking: up to 7 cars"}},
		"added detail":            {{Title: "No smoking indoors", Description: "Or a $500 fee"}},
		"same rule twice":         {{Title: "No fireworks"}, {Title: "No fireworks"}},
		"two versions of a rule":  {{Title: "No smoking indoors"}, {Title: "No smoking anywhere on the property"}},
		"blank":                   {{Title: "  "}},
		"unfilled template slots": {{Title: "Parking: up to {0}"}},
	}
	for name, rules := range refused {
		t.Run(name, func(t *testing.T) {
			if err := validateRules(rules); !errors.Is(err, ErrInvalidListing) {
				t.Fatalf("error = %v", err)
			}
		})
	}
}

func TestEveryListedChoiceCanBeSaved(t *testing.T) {
	for title := range ruleKeysByTitle {
		if err := validateRules([]HouseRule{{Title: title}}); err != nil {
			t.Fatalf("%q: %v", title, err)
		}
	}
}
