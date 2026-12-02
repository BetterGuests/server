package identity

import (
	"testing"
	"time"
)

func TestNamesMatch(t *testing.T) {
	for _, tc := range []struct {
		name     string
		document NameParts
		typed    AccountName
		want     bool
	}{
		{"same name", NameParts{First: "JASON", Last: "COAWETTE"}, AccountName{"Jason", "Coawette"}, true},
		{"middle name on the card", NameParts{First: "JASON", Middle: "LEE", Last: "COAWETTE"}, AccountName{"Jason", "Coawette"}, true},
		{"accents and case", NameParts{First: "JOSE", Last: "GARCIA"}, AccountName{"José", "García"}, true},
		{"hyphenated surname typed in full", NameParts{First: "ANA", Last: "SMITH-JONES"}, AccountName{"Ana", "Smith-Jones"}, true},
		{"card shows only one surname", NameParts{First: "ANA", Last: "JONES"}, AccountName{"Ana", "Smith Jones"}, true},
		{"typed first is the card's middle name", NameParts{First: "JAMES", Middle: "ROBERT", Last: "LEE"}, AccountName{"Robert", "Lee"}, true},
		{"different surname", NameParts{First: "JASON", Last: "SMITH"}, AccountName{"Jason", "Coawette"}, false},
		{"different first name", NameParts{First: "MICHAEL", Last: "COAWETTE"}, AccountName{"Mike", "Coawette"}, false},
		{"partial surname does not match", NameParts{First: "JASON", Last: "COAWETTES"}, AccountName{"Jason", "Coawette"}, false},
		{"card without a name", NameParts{}, AccountName{"Jason", "Coawette"}, false},
		{"account without a name", NameParts{First: "JASON", Last: "COAWETTE"}, AccountName{}, false},
		{"account with only a first name", NameParts{First: "JASON", Last: "COAWETTE"}, AccountName{First: "Jason"}, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if got := NamesMatch(tc.document, tc.typed); got != tc.want {
				t.Fatalf("NamesMatch = %v, want %v", got, tc.want)
			}
		})
	}
}

func cleanLicense() LicenseFacts {
	return LicenseFacts{
		Read: true, Jurisdiction: "AZ", Country: "USA",
		BirthDate: time.Date(1985, 4, 2, 0, 0, 0, 0, time.UTC),
		ExpiresOn: time.Date(2030, 4, 2, 0, 0, 0, 0, time.UTC),
		Name:      NameParts{First: "JASON", Last: "COAWETTE"},
	}
}

var now = time.Date(2026, 12, 2, 0, 0, 0, 0, time.UTC)

func TestCleanLicenseWithMatchingNameIsAutoApprovable(t *testing.T) {
	license := cleanLicense()
	outcome := Assess(DriversLicense, nil, license, PassportFacts{}, now).
		withNameCheck(DriversLicense, license, PassportFacts{}, AccountName{"Jason", "Coawette"})
	if !outcome.CleanMatch() {
		t.Fatalf("not auto approvable: %+v %v", outcome.Reasons, outcome.Signals)
	}
}

func TestNameMismatchGoesToAPerson(t *testing.T) {
	license := cleanLicense()
	outcome := Assess(DriversLicense, nil, license, PassportFacts{}, now).
		withNameCheck(DriversLicense, license, PassportFacts{}, AccountName{"Someone", "Else"})
	if outcome.CleanMatch() || len(outcome.Reasons) != 1 || outcome.Reasons[0] != ReasonNameMismatch {
		t.Fatalf("reasons = %v", outcome.Reasons)
	}
}

func TestMissingAccountNameGoesToAPerson(t *testing.T) {
	license := cleanLicense()
	outcome := Assess(DriversLicense, nil, license, PassportFacts{}, now).
		withNameCheck(DriversLicense, license, PassportFacts{}, AccountName{})
	if outcome.CleanMatch() || outcome.Reasons[0] != ReasonNameMissing {
		t.Fatalf("reasons = %v", outcome.Reasons)
	}
}

func TestExpiredLicenseWithMatchingNameIsNotAutoApprovable(t *testing.T) {
	license := cleanLicense()
	license.ExpiresOn = time.Date(2025, 1, 1, 0, 0, 0, 0, time.UTC)
	outcome := Assess(DriversLicense, nil, license, PassportFacts{}, now).
		withNameCheck(DriversLicense, license, PassportFacts{}, AccountName{"Jason", "Coawette"})
	if outcome.CleanMatch() {
		t.Fatal("an expired license was auto approvable")
	}
}

func TestUnreadBarcodeIsNeverAutoApprovable(t *testing.T) {
	outcome := Assess(DriversLicense, nil, LicenseFacts{}, PassportFacts{}, now).
		withNameCheck(DriversLicense, LicenseFacts{}, PassportFacts{}, AccountName{"Jason", "Coawette"})
	if outcome.CleanMatch() {
		t.Fatal("an unread barcode was auto approvable")
	}
}
