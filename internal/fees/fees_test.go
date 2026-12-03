package fees

import "testing"

func TestHostBookingFeeIsEightPercentPlusThirtyCents(t *testing.T) {
	tests := []struct {
		name string
		base int
		want int
	}{
		{"nothing", 0, 0},
		{"negative", -100, 0},
		{"one night", 20000, 1630},
		{"rounds down under half a cent", 10010, 831},
		{"rounds up over half a cent", 10070, 836},
		{"small stay", 100, 38},
	}
	for _, test := range tests {
		if got := HostBookingFee(test.base); got != test.want {
			t.Errorf("%s: fee on %d = %d, want %d", test.name, test.base, got, test.want)
		}
	}
}
