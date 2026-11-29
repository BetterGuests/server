package verification

import (
	"errors"
	"strings"
	"testing"
	"time"
)

const barcodeHeader = "@\n\x1e\rANSI 636035090002DL00410288ZI03290015DL"

func barcodeText(elements ...string) string {
	return barcodeHeader + strings.Join(elements, "\n") + "\r"
}

func americanLicense() []string {
	return []string{
		"DAQD12345678901", "DCSMORGAN", "DACALEX", "DADJAMIE", "DCUJR",
		"DBB04091990", "DBA04092030", "DAJIL", "DCGUSA",
	}
}

func TestParseLicenseBarcodeReadsAnAmericanLicense(t *testing.T) {
	got, err := parseLicenseBarcode(barcodeText(americanLicense()...))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	want := LicenseBarcode{
		Name:           IDName{First: "ALEX", Middle: "JAMIE", Last: "MORGAN", Suffix: "JR"},
		BirthDate:      "1990-04-09",
		ExpiresOn:      "2030-04-09",
		DocumentNumber: "D12345678901",
		Jurisdiction:   "IL",
		Country:        "USA",
	}
	if got != want {
		t.Fatalf("got %+v, want %+v", got, want)
	}
}

func TestParseLicenseBarcodeReadsCanadianDatesYearFirst(t *testing.T) {
	got, err := parseLicenseBarcode(barcodeText(
		"DAQA1234", "DCSROY", "DACSAM", "DBB19881231", "DBA20291231", "DAJON", "DCGCAN"))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if got.BirthDate != "1988-12-31" || got.ExpiresOn != "2029-12-31" {
		t.Fatalf("got dates %s and %s", got.BirthDate, got.ExpiresOn)
	}
}

func TestParseLicenseBarcodeReadsOlderCombinedNames(t *testing.T) {
	got, err := parseLicenseBarcode(barcodeText(
		"DAQA1234", "DAAMORGAN,ALEX,JAMIE", "DBB04091990", "DBA04092030"))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	want := IDName{First: "ALEX", Middle: "JAMIE", Last: "MORGAN"}
	if got.Name != want {
		t.Fatalf("got %+v, want %+v", got.Name, want)
	}
}

func TestParseLicenseBarcodeSplitsSharedGivenNames(t *testing.T) {
	got, err := parseLicenseBarcode(barcodeText(
		"DAQA1234", "DCSMORGAN", "DCTALEX,JAMIE", "DBB04091990", "DBA04092030"))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if got.Name.First != "ALEX" || got.Name.Middle != "JAMIE" {
		t.Fatalf("got %+v", got.Name)
	}
}

func TestParseLicenseBarcodeTreatsPlaceholdersAsEmpty(t *testing.T) {
	got, err := parseLicenseBarcode(barcodeText(
		"DAQA1234", "DCSMORGAN", "DACALEX", "DADNONE", "DBB04091990", "DBA04092030"))
	if err != nil {
		t.Fatalf("parse: %v", err)
	}
	if got.Name.Middle != "" {
		t.Fatalf("got middle name %q", got.Name.Middle)
	}
}

func TestParseLicenseBarcodeRefusesAnythingButACompleteLicense(t *testing.T) {
	cases := map[string]string{
		"empty":               "",
		"a web address":       "https://example.com/DLDAQ1",
		"no document number":  barcodeText("DCSMORGAN", "DACALEX", "DBB04091990", "DBA04092030"),
		"no name":             barcodeText("DAQA1234", "DBB04091990", "DBA04092030"),
		"no birth date":       barcodeText("DAQA1234", "DCSMORGAN", "DACALEX", "DBA04092030"),
		"impossible date":     barcodeText("DAQA1234", "DCSMORGAN", "DACALEX", "DBB13451990", "DBA04092030"),
		"no expiry":           barcodeText("DAQA1234", "DCSMORGAN", "DACALEX", "DBB04091990"),
		"longer than a card":  barcodeText(append(americanLicense(), "DZZ"+strings.Repeat("A", maxBarcodeBytes))...),
		"header without body": barcodeHeader,
	}
	for name, text := range cases {
		t.Run(name, func(t *testing.T) {
			if _, err := parseLicenseBarcode(text); !errors.Is(err, ErrNotLicenseBarcode) {
				t.Fatalf("got %v, want ErrNotLicenseBarcode", err)
			}
		})
	}
}

func TestLicenseBarcodeExpiresAfterItsLastDay(t *testing.T) {
	license := LicenseBarcode{ExpiresOn: "2030-04-09"}
	lastDay := time.Date(2030, 4, 9, 23, 0, 0, 0, time.UTC)
	if license.expired(lastDay) {
		t.Fatal("expired on its last day")
	}
	if !license.expired(lastDay.Add(2 * time.Hour)) {
		t.Fatal("still valid the next day")
	}
}
