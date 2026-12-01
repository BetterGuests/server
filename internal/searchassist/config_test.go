package searchassist

import "testing"

func TestSmartSearchStaysOffUnlessSwitchedOnWithAKey(t *testing.T) {
	cases := map[string]struct {
		toggle, key string
		enabled     bool
	}{
		"on with a key":       {"true", "key", true},
		"spaces are ignored":  {" true ", "key", true},
		"unset":               {"", "key", false},
		"switched off":        {"false", "key", false},
		"some other word":     {"yes", "key", false},
		"on without any key":  {"true", "", false},
		"off without any key": {"", "", false},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			values := map[string]string{toggleVariable: test.toggle, "ANTHROPIC_API_KEY": test.key}
			_, enabled := ConfigFromLookup(func(name string) string { return values[name] })
			if enabled != test.enabled {
				t.Fatalf("enabled = %v, want %v", enabled, test.enabled)
			}
		})
	}
}
