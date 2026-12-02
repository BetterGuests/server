package identity

import (
	"context"
	"errors"
	"slices"
	"testing"
	"time"

	"github.com/google/uuid"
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

var missouriLicense = LicenseFacts{Read: true, Jurisdiction: "MO", Country: "USA",
	ExpiresOn: time.Now().AddDate(2, 0, 0), BirthDate: time.Date(1990, 1, 2, 0, 0, 0, 0, time.UTC)}

func TestBarcodesAreReadOnlyWhereTheLawAndTheGuestAllow(t *testing.T) {
	objects := newMemoryObjects()
	documents := []Document{{Side: SideFront, ObjectKey: "f"}, {Side: SideBack, ObjectKey: "b"}}
	for _, document := range documents {
		_ = objects.Write(context.Background(), document.ObjectKey, "image/jpeg", []byte{1})
	}
	for _, tc := range []struct {
		name      string
		issuer    Issuer
		barcode   LicenseFacts
		wantReads int
		withheld  bool
	}{
		{"Missouri is read", Issuer{Region: "MO"}, missouriLicense, 1, false},
		{"Texas is never read", Issuer{Region: "TX"}, missouriLicense, 0, true},
		{"Virginia is never read", Issuer{Region: "VA"}, missouriLicense, 0, true},
		{"Oregon is never read", Issuer{Region: "or"}, missouriLicense, 0, true},
		{"Nebraska is never read", Issuer{Region: "NE"}, missouriLicense, 0, true},
		{"a guest who opts out is never read", Issuer{Region: "MO", SkipBarcode: true}, missouriLicense, 0, true},
		{"no answer reads as before", Issuer{}, missouriLicense, 1, false},
		{"a Texas barcode under a wrong answer is dropped unused", Issuer{Region: "MO"},
			LicenseFacts{Read: true, Jurisdiction: "TX", Country: "USA", ExpiresOn: missouriLicense.ExpiresOn, BirthDate: missouriLicense.BirthDate}, 1, true},
	} {
		t.Run(tc.name, func(t *testing.T) {
			reads := 0
			service := NewService(nil, objects, countingReader{license: tc.barcode, reads: &reads})
			outcome, licenseState, err := service.process(context.Background(), DriversLicense, documents, tc.issuer)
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
			// A withheld barcode names no state, so the selfie check can't run on it.
			if tc.withheld && licenseState != "" {
				t.Fatalf("withheld barcode still gave the selfie check a state: %q", licenseState)
			}
			if tc.withheld && outcome.Assurance != AssuranceDocumentReceived {
				t.Fatalf("withheld barcode still used: %+v", outcome)
			}
		})
	}
}

func TestOnlyTheFrontIsCollectedWhenTheBarcodeWontBeRead(t *testing.T) {
	if got := requiredSides(DriversLicense, Issuer{Region: "MO"}); !slices.Equal(got, []Side{SideFront, SideBack}) {
		t.Fatalf("Missouri: %v", got)
	}
	for _, issuer := range []Issuer{{Region: "TX"}, {Region: "NE"}, {Region: "MO", SkipBarcode: true}} {
		if got := requiredSides(StateID, issuer); !slices.Equal(got, []Side{SideFront}) {
			t.Fatalf("%+v: %v", issuer, got)
		}
	}
	if got := requiredSides(Passport, Issuer{Region: "TX"}); !slices.Equal(got, []Side{SidePassport}) {
		t.Fatalf("passport: %v", got)
	}
}

func TestPassportOnlyStatesRefuseLicensePhotosBeforeAnythingIsStored(t *testing.T) {
	objects := newMemoryObjects()
	service := NewService(nil, objects, nil)
	for _, region := range []string{"NH", "RI"} {
		_, _, err := service.Upload(context.Background(), uuid.New(), uuid.New(), DriversLicense, SideFront, []byte{0xFF, 0xD8, 0xFF}, Issuer{Region: region})
		if !errors.Is(err, ErrPassportOnly) {
			t.Fatalf("%s: err = %v", region, err)
		}
	}
	_, _, err := service.Upload(context.Background(), uuid.New(), uuid.New(), DriversLicense, SideBack, []byte{0xFF, 0xD8, 0xFF}, Issuer{Region: "TX"})
	if !errors.Is(err, ErrWrongSide) {
		t.Fatalf("Texas back: err = %v", err)
	}
	if objects.count() != 0 {
		t.Fatal("a refused photo was stored")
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
