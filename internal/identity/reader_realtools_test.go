package identity

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// TestRealReadersOnSyntheticDocuments runs the production DocumentReader,
// with the real ZXingReader and tesseract binaries on PATH, against the
// synthetic photos in testdata (made by testdata/generate.py: fake data, no
// faces). It's skipped unless IDENTITY_REAL_TOOLS=1, because those tools are
// in the Railway image (railpack.json) but not on every developer machine.
//
// Each photo first goes through Accept, exactly like an upload, so the
// readers see the re-encoded JPEG the service would store.
func TestRealReadersOnSyntheticDocuments(t *testing.T) {
	if os.Getenv("IDENTITY_REAL_TOOLS") != "1" {
		t.Skip("set IDENTITY_REAL_TOOLS=1 with ZXingReader and tesseract on PATH")
	}
	reader := NewDocumentReader()
	reader.now = func() time.Time { return time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC) }
	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Minute)
	defer cancel()
	accepted := func(t *testing.T, name string) []byte {
		t.Helper()
		raw, err := os.ReadFile(filepath.Join("testdata", name))
		if err != nil {
			t.Fatal(err)
		}
		photo, err := Accept(raw)
		if err != nil {
			t.Fatalf("intake refused %s: %v", name, err)
		}
		return photo.JPEG
	}

	t.Run("license barcode", func(t *testing.T) {
		facts, err := reader.ReadLicense(ctx, accepted(t, "license_back.jpg"))
		if err != nil {
			t.Fatal(err)
		}
		if !facts.Read || facts.Jurisdiction != "IL" || facts.Country != "USA" ||
			facts.ExpiresOn.Format("2006-01-02") != "2031-04-09" || facts.BirthDate.Format("2006-01-02") != "1990-04-09" {
			t.Fatalf("license facts = %+v", facts)
		}
		outcome := Assess(DriversLicense, nil, facts, PassportFacts{}, reader.now())
		if outcome.Assurance != AssuranceFormatValidated || len(outcome.Reasons) != 0 ||
			outcome.IssuingRegion != "" || outcome.DocumentExpires != nil {
			t.Fatalf("license outcome = %+v", outcome)
		}
	})

	t.Run("passport MRZ", func(t *testing.T) {
		facts, err := reader.ReadPassport(ctx, accepted(t, "passport_page.jpg"))
		if err != nil {
			t.Fatal(err)
		}
		if !facts.Read || !facts.MRZ.ChecksPass() || facts.MRZ.IssuingState != "UTO" ||
			facts.MRZ.ExpiresOn.Format("2006-01-02") != "2031-04-09" {
			t.Fatalf("passport facts = %+v", facts)
		}
		outcome := Assess(Passport, nil, LicenseFacts{}, facts, reader.now())
		if outcome.Assurance != AssuranceFormatValidated || outcome.IssuingCountry != "UTO" {
			t.Fatalf("passport outcome = %+v", outcome)
		}
	})

	t.Run("a photo with no barcode is unreadable, not an error", func(t *testing.T) {
		if _, err := reader.ReadLicense(ctx, accepted(t, "passport_page.jpg")); err != ErrUnreadable {
			t.Fatalf("err = %v", err)
		}
	})
}
