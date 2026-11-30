package identity

import (
	"testing"
	"time"
)

// Real Tesseract 4.1.1 output on testdata/passport_page.jpg (synthetic).
var tesseractReadings = []string{
	"P<UTOSAMPLE<<TEST<PERSONC<<<<<<6KK6KC6K0606\nX1234567<7UT09004090F3104091<<<<<QQ\n",
	"P<UTOSAMPLE<<TEST<PERSONK<<<<\nX1234567<7UT09004090F3104091<<<<<<QQ\n",
}

func TestRepairRecoversRealTesseractMisreads(t *testing.T) {
	now := time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC)
	for _, reading := range tesseractReadings {
		mrz, err := ParseTD3(repairMRZ(reading), now)
		if err != nil {
			t.Fatalf("%q: %v", reading, err)
		}
		if !mrz.ChecksPass() || mrz.IssuingState != "UTO" || mrz.Nationality != "UTO" ||
			mrz.DocumentNumber != "X1234567" || mrz.ExpiresOn.Format("2006-01-02") != "2031-04-09" {
			t.Fatalf("%q: repaired to %+v", reading, mrz)
		}
	}
}

func TestRepairCanNotManufactureAPass(t *testing.T) {
	now := time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC)
	// A wrong expiry digit (8 instead of 9) is still a digit, so the repair
	// keeps it and the expiry check digit fails.
	misread := "P<UTOSAMPLE<<TEST<PERSON<<<<<<<<<<<<<<<<<<<<\nX1234567<7UTO9004090F3104081<<<<<<<<<<<<<<00\n"
	mrz, err := ParseTD3(repairMRZ(misread), now)
	if err != nil {
		t.Fatal(err)
	}
	if mrz.ChecksPass() {
		t.Fatal("a misread digit passed its check after repair")
	}
}

func TestRepairLeavesAGoodZoneAlone(t *testing.T) {
	specimen := "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10"
	if got := repairMRZ(specimen); got[45:] != specimen[45:] || got[:5] != specimen[:5] {
		t.Fatalf("repair changed a correct zone:\n%s", got)
	}
	if got := repairMRZ("no zone here"); got != "no zone here" {
		t.Fatalf("got %q", got)
	}
}
