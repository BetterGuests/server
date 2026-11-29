package identityproxy

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestNativeOnlyNeedsTheNativeService(t *testing.T) {
	cases := []struct {
		value   string
		enabled bool
		want    bool
		wantErr bool
	}{
		{"", true, false, false},
		{"false", true, false, false},
		{"true", true, true, false},
		{"true", false, false, true},
		{"maybe", true, false, true},
	}
	for _, tc := range cases {
		got, err := NativeOnlyFromLookup(lookup(map[string]string{"NATIVE_ID_CHECK_ONLY": tc.value}), tc.enabled)
		if got != tc.want || (err != nil) != tc.wantErr {
			t.Errorf("%q enabled=%v: got %v, %v", tc.value, tc.enabled, got, err)
		}
	}
}

func TestVendorCheckRetiredPointsToTheNativeCheck(t *testing.T) {
	response := httptest.NewRecorder()
	VendorCheckRetired(response, httptest.NewRequest(http.MethodPost, "/api/v1/verification/inquiries", nil))
	if response.Code != http.StatusGone || !strings.Contains(response.Body.String(), "use_native_id_check") {
		t.Fatalf("%d %s", response.Code, response.Body.String())
	}
}
