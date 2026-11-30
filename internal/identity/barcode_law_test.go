package identity

import (
	"context"
	"testing"
	"time"
)

// countingReader records whether a license barcode was read.
type countingReader struct {
	license LicenseFacts
	reads   *int
}

func (reader countingReader) ReadLicense(context.Context, []byte) (LicenseFacts, error) {
	*reader.reads++
	return reader.license, nil
}

func (reader countingReader) ReadPassport(context.Context, []byte) (PassportFacts, error) {
	return PassportFacts{}, nil
}

func TestBarcodesFromRestrictedStatesAreNeverRead(t *testing.T) {
	objects := newMemoryObjects()
	documents := []Document{{Side: SideFront, ObjectKey: "f"}, {Side: SideBack, ObjectKey: "b"}}
	for _, document := range documents {
		_ = objects.Write(context.Background(), document.ObjectKey, "image/jpeg", []byte{1})
	}
	missouri := LicenseFacts{Read: true, Jurisdiction: "MO", Country: "USA",
		ExpiresOn: time.Now().AddDate(2, 0, 0), BirthDate: time.Date(1990, 1, 2, 0, 0, 0, 0, time.UTC)}
	for _, tc := range []struct {
		name      string
		issuer    string
		barcode   LicenseFacts
		wantReads int
		withheld  bool
	}{
		{"New Hampshire is never scanned", "NH", missouri, 0, true},
		{"Rhode Island is never scanned", "ri", missouri, 0, true},
		{"Missouri is scanned", "MO", missouri, 1, false},
		{"no answer scans as before", "", missouri, 1, false},
		{"a Rhode Island barcode under a wrong answer is dropped unused", "MO",
			LicenseFacts{Read: true, Jurisdiction: "RI", Country: "USA", ExpiresOn: missouri.ExpiresOn, BirthDate: missouri.BirthDate}, 1, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reads := 0
			service := NewService(nil, objects, countingReader{license: tc.barcode, reads: &reads})
			outcome, err := service.process(context.Background(), DriversLicense, documents, tc.issuer)
			if err != nil {
				t.Fatal(err)
			}
			if reads != tc.wantReads {
				t.Fatalf("barcode read %d times, want %d", reads, tc.wantReads)
			}
			_, flagged := outcome.Signals["barcode_not_scanned"]
			if flagged != tc.withheld {
				t.Fatalf("withheld = %v, signals %v", flagged, outcome.Signals)
			}
			if tc.withheld && (outcome.Assurance != AssuranceDocumentReceived || outcome.Signals["barcode_read"] != false) {
				t.Fatalf("withheld barcode still used: %+v", outcome)
			}
		})
	}
}

func TestIssuerCodes(t *testing.T) {
	for _, good := range []string{"NH", "MO", "ON"} {
		if !validIssuer(good) {
			t.Errorf("%s refused", good)
		}
	}
	for _, bad := range []string{"", "nh", "N", "NHX", "1A"} {
		if validIssuer(bad) {
			t.Errorf("%q accepted", bad)
		}
	}
}
