package fees

import "testing"

func TestHostBookingFeeIsFivePercentPlusThirtyCents(t *testing.T) {
	tests := []struct {
		name string
		base int
		want int
	}{
		{"nothing", 0, 0},
		{"negative", -100, 0},
		{"one night", 20000, 1030},
		{"rounds half a cent up", 10010, 531},
		{"small stay", 100, 35},
	}
	for _, test := range tests {
		if got := HostBookingFee(test.base); got != test.want {
			t.Errorf("%s: fee on %d = %d, want %d", test.name, test.base, got, test.want)
		}
	}
}
