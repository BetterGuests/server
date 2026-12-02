package identity

import (
	"slices"
	"time"
)

// LicenseFacts is what the PDF417 barcode on a license or state ID gave us.
// It's held in memory only while one session is assessed.
type LicenseFacts struct {
	Read         bool
	ExpiresOn    time.Time
	BirthDate    time.Time
	Jurisdiction string // two-letter state or province
	Name         NameParts
	Country      string // "USA" or "CAN"
}

// PassportFacts is what the MRZ gave us, also memory only.
type PassportFacts struct {
	Read bool
	MRZ  MRZ
}

type Outcome struct {
	Assurance       Assurance
	Reasons         []ReviewReason
	Signals         map[string]any
	IssuingCountry  string
	IssuingRegion   string
	DocumentExpires *time.Time
	Face            *FaceMatch
}

// Assess grades a submission. It never approves anyone: every outcome goes
// to a reviewer (ActionProcessed), and the reasons tell them what to look at.
// A failed read is a reason for a person to look, not a rejection, so poor
// cameras, unfamiliar formats or disability-related capture problems don't
// shut anyone out.
func Assess(kind DocumentType, qualities []Quality, license LicenseFacts, passport PassportFacts, now time.Time) Outcome {
	outcome := Outcome{Assurance: AssuranceDocumentReceived, Signals: map[string]any{}}
	add := func(reason ReviewReason) {
		if !slices.Contains(outcome.Reasons, reason) {
			outcome.Reasons = append(outcome.Reasons, reason)
		}
	}
	for _, quality := range qualities {
		if len(quality.Problems) > 0 {
			add(ReasonQualityLow)
			outcome.Signals["quality_problems"] = quality.Problems
		}
	}
	today := now.UTC().Truncate(24 * time.Hour)
	switch kind {
	case DriversLicense, StateID:
		outcome.Signals["barcode_read"] = license.Read
		if !license.Read {
			add(ReasonBarcodeUnreadable)
			break
		}
		outcome.Assurance = AssuranceDocumentReadable
		if underAge(license.BirthDate, today) {
			add(ReasonUnderAge)
		}
		// Nothing read from a license barcode is kept, not even the issuing
		// state or expiry month: California Civil Code 1798.90.1(a)(3) bars
		// retaining electronically read license data beyond the permitted
		// purpose, Texas Transportation Code 521.126(b)(2) bars keeping a
		// database of it, and 625 ILCS 5/6-117.1(a) limits storage to what's
		// strictly necessary. Only yes/no results are stored.
		consistent := !license.BirthDate.IsZero() && license.BirthDate.Before(today) &&
			license.ExpiresOn.After(license.BirthDate) && upperLetters(license.Jurisdiction, 2) != "" &&
			countryFromBarcode(license.Country) != ""
		outcome.Signals["fields_consistent"] = consistent
		if !consistent {
			add(ReasonFieldsInconsistent)
		}
		if !license.ExpiresOn.IsZero() && license.ExpiresOn.Before(today) {
			add(ReasonDocumentExpired)
		}
		if consistent && !slices.Contains(outcome.Reasons, ReasonDocumentExpired) && !slices.Contains(outcome.Reasons, ReasonUnderAge) {
			outcome.Assurance = AssuranceFormatValidated
		}
	case Passport:
		outcome.Signals["mrz_read"] = passport.Read
		if !passport.Read {
			add(ReasonMRZUnreadable)
			break
		}
		outcome.Assurance = AssuranceDocumentReadable
		mrz := passport.MRZ
		if underAge(mrz.BirthDate, today) {
			add(ReasonUnderAge)
		}
		outcome.IssuingCountry = upperLetters(mrz.IssuingState, 3)
		outcome.DocumentExpires = monthOf(mrz.ExpiresOn)
		outcome.Signals["mrz_checks_pass"] = mrz.ChecksPass()
		if !mrz.ChecksPass() {
			add(ReasonMRZCheckFailed)
			outcome.Signals["mrz_failed_fields"] = mrz.Failed
		}
		if !mrz.ExpiresOn.IsZero() && mrz.ExpiresOn.Before(today) {
			add(ReasonDocumentExpired)
		}
		if mrz.ChecksPass() && !slices.Contains(outcome.Reasons, ReasonDocumentExpired) && !slices.Contains(outcome.Reasons, ReasonUnderAge) {
			outcome.Assurance = AssuranceFormatValidated
		}
	default:
		add(ReasonUnsupportedDocument)
	}
	if outcome.Reasons == nil {
		outcome.Reasons = []ReviewReason{}
	}
	return outcome
}

func underAge(born, today time.Time) bool {
	return !born.IsZero() && !born.After(today) && born.AddDate(adultAge, 0, 0).After(today)
}

func monthOf(day time.Time) *time.Time {
	if day.IsZero() {
		return nil
	}
	month := time.Date(day.Year(), day.Month(), 1, 0, 0, 0, 0, time.UTC)
	return &month
}

func upperLetters(value string, length int) string {
	if len(value) != length {
		return ""
	}
	for _, letter := range value {
		if letter < 'A' || letter > 'Z' {
			return ""
		}
	}
	return value
}

func countryFromBarcode(country string) string {
	switch country {
	case "USA", "CAN":
		return country
	case "":
		return "USA" // AAMVA barcodes from US states often omit DCG
	}
	return ""
}
