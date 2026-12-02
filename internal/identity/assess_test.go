package identity

import (
	"slices"
	"testing"
	"time"
)

var assessNow = time.Date(2026, 11, 29, 12, 0, 0, 0, time.UTC)

func TestAssessNeverApprovesAndExplainsWhatToCheck(t *testing.T) {
	goodLicense := LicenseFacts{Read: true, ExpiresOn: assessNow.AddDate(3, 0, 0), BirthDate: time.Date(1990, 5, 1, 0, 0, 0, 0, time.UTC), Jurisdiction: "IL", Country: "USA"}
	goodPassport := PassportFacts{Read: true, MRZ: MRZ{IssuingState: "USA", ExpiresOn: assessNow.AddDate(5, 0, 0)}}
	cases := []struct {
		name      string
		kind      DocumentType
		qualities []Quality
		license   LicenseFacts
		passport  PassportFacts
		assurance Assurance
		reasons   []ReviewReason
	}{
		{"readable current license", DriversLicense, nil, goodLicense, PassportFacts{}, AssuranceFormatValidated, nil},
		{"license barcode unreadable", StateID, nil, LicenseFacts{}, PassportFacts{}, AssuranceDocumentReceived, []ReviewReason{ReasonBarcodeUnreadable}},
		{"expired license", DriversLicense, nil, LicenseFacts{Read: true, ExpiresOn: assessNow.AddDate(0, -1, 0), BirthDate: goodLicense.BirthDate, Jurisdiction: "IL"}, PassportFacts{}, AssuranceDocumentReadable, []ReviewReason{ReasonDocumentExpired}},
		{"license born in the future", DriversLicense, nil, LicenseFacts{Read: true, ExpiresOn: goodLicense.ExpiresOn, BirthDate: assessNow.AddDate(1, 0, 0), Jurisdiction: "IL"}, PassportFacts{}, AssuranceDocumentReadable, []ReviewReason{ReasonFieldsInconsistent}},
		{"readable current passport", Passport, nil, LicenseFacts{}, goodPassport, AssuranceFormatValidated, nil},
		{"passport MRZ unreadable", Passport, nil, LicenseFacts{}, PassportFacts{}, AssuranceDocumentReceived, []ReviewReason{ReasonMRZUnreadable}},
		{"passport check digit wrong", Passport, nil, LicenseFacts{}, PassportFacts{Read: true, MRZ: MRZ{IssuingState: "CAN", ExpiresOn: goodPassport.MRZ.ExpiresOn, Failed: []string{"document_number"}}}, AssuranceDocumentReadable, []ReviewReason{ReasonMRZCheckFailed}},
		{"blurry photo is a hint, not a rejection", Passport, []Quality{{Problems: []string{"blurry"}}}, LicenseFacts{}, goodPassport, AssuranceFormatValidated, []ReviewReason{ReasonQualityLow}},
		{"unknown document", DocumentType("library_card"), nil, LicenseFacts{}, PassportFacts{}, AssuranceDocumentReceived, []ReviewReason{ReasonUnsupportedDocument}},
	}
	for _, tc := range cases {
		outcome := Assess(tc.kind, tc.qualities, tc.license, tc.passport, assessNow)
		if outcome.Assurance != tc.assurance {
			t.Errorf("%s: assurance %s, want %s", tc.name, outcome.Assurance, tc.assurance)
		}
		if len(outcome.Reasons) != len(tc.reasons) {
			t.Errorf("%s: reasons %v, want %v", tc.name, outcome.Reasons, tc.reasons)
			continue
		}
		for _, reason := range tc.reasons {
			if !slices.Contains(outcome.Reasons, reason) {
				t.Errorf("%s: missing reason %s in %v", tc.name, reason, outcome.Reasons)
			}
		}
	}
}

func TestAssessKeepsNothingFromALicenseBarcode(t *testing.T) {
	outcome := Assess(DriversLicense, nil, LicenseFacts{
		Read: true, ExpiresOn: assessNow.AddDate(2, 0, 0), BirthDate: time.Date(1990, 5, 1, 0, 0, 0, 0, time.UTC),
		Jurisdiction: "CA", Country: "USA",
	}, PassportFacts{}, assessNow)
	if outcome.IssuingRegion != "" || outcome.IssuingCountry != "" || outcome.DocumentExpires != nil {
		t.Fatalf("license barcode data would be stored: %+v", outcome)
	}
	for key, value := range outcome.Signals {
		if _, isBool := value.(bool); !isBool {
			t.Fatalf("signal %s is %T; only yes/no results may be kept from a license", key, value)
		}
	}
	if outcome.Assurance != AssuranceFormatValidated {
		t.Fatalf("assurance = %s", outcome.Assurance)
	}
}

func TestAssessKeepsOnlyNonIdentifyingFacts(t *testing.T) {
	outcome := Assess(Passport, nil, LicenseFacts{}, PassportFacts{Read: true, MRZ: MRZ{
		IssuingState: "GBR", Surname: "SAMPLE", GivenNames: "TEST", DocumentNumber: "123456789",
		ExpiresOn: time.Date(2031, 7, 14, 0, 0, 0, 0, time.UTC),
	}}, assessNow)
	if outcome.IssuingCountry != "GBR" || outcome.DocumentExpires == nil || outcome.DocumentExpires.Day() != 1 {
		t.Fatalf("outcome = %+v", outcome)
	}
	for key, value := range outcome.Signals {
		if text, ok := value.(string); ok && (text == "SAMPLE" || text == "123456789") {
			t.Fatalf("signal %s leaks a document field", key)
		}
	}
}

func TestAnIDBelongingToSomeoneUnderEighteenIsFlagged(t *testing.T) {
	now := time.Date(2026, 12, 1, 15, 0, 0, 0, time.UTC)
	born := func(day int) time.Time { return time.Date(2008, 12, day, 0, 0, 0, 0, time.UTC) }
	for name, tc := range map[string]struct {
		born time.Time
		want bool
	}{"eighteen today": {born(1), false}, "eighteen tomorrow": {born(2), true}, "birth date unread": {time.Time{}, false}} {
		license := LicenseFacts{Read: true, BirthDate: tc.born, ExpiresOn: now.AddDate(4, 0, 0), Jurisdiction: "AZ", Country: "USA"}
		passport := PassportFacts{Read: true, MRZ: MRZ{IssuingState: "USA", BirthDate: tc.born, ExpiresOn: now.AddDate(4, 0, 0)}}
		for kind, outcome := range map[DocumentType]Outcome{
			DriversLicense: Assess(DriversLicense, nil, license, PassportFacts{}, now),
			Passport:       Assess(Passport, nil, LicenseFacts{}, passport, now),
		} {
			if slices.Contains(outcome.Reasons, ReasonUnderAge) != tc.want {
				t.Errorf("%s, %s: %v", name, kind, outcome.Reasons)
			}
			if tc.want && outcome.Assurance == AssuranceFormatValidated {
				t.Errorf("%s, %s: an under-age ID must not read as validated", name, kind)
			}
		}
	}
}
