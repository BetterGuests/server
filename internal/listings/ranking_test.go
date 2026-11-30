package listings

import "testing"

func TestTopPercentNeedsEnoughRatedListingsAndAHighRank(t *testing.T) {
	cases := []struct {
		name           string
		rated, atLeast int
		want           int
	}{
		{"best of twenty", 20, 1, 5},
		{"two of twenty sit exactly on the cutoff", 20, 2, 10},
		{"three of twenty fall below the cutoff", 20, 3, 0},
		{"too few rated listings", 19, 1, 0},
		{"unrated listing", 40, 0, 0},
		{"rounds up so the claim is never overstated", 30, 1, 4},
		{"a large tie at the top earns nothing", 40, 20, 0},
	}
	for _, testCase := range cases {
		if got := topPercent(testCase.rated, testCase.atLeast); got != testCase.want {
			t.Errorf("%s: topPercent(%d, %d) = %d, want %d", testCase.name, testCase.rated, testCase.atLeast, got, testCase.want)
		}
	}
}
