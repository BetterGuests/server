package fees

import "testing"

func TestHostBookingFeeIsTenPercentPlusThirtyCents(t *testing.T) {
	tests := []struct {
		name string
		base int
		want int
	}{
		{"nothing", 0, 0},
		{"negative", -100, 0},
		{"one night", 20000, 2030},
		{"rounds down under half a cent", 10004, 1030},
		{"rounds up over half a cent", 10005, 1031},
		{"small stay", 100, 40},
	}
	for _, test := range tests {
		if got := HostBookingFee(test.base); got != test.want {
			t.Errorf("%s: fee on %d = %d, want %d", test.name, test.base, got, test.want)
		}
	}
}
