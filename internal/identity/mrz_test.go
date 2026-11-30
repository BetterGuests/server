package identity

import (
	"errors"
	"strings"
	"testing"
	"time"
)

var mrzNow = time.Date(2026, 11, 29, 0, 0, 0, 0, time.UTC)

// The ICAO Doc 9303 specimen passport ("Utopia", Anna Maria Eriksson). It's
// a published sample, not a real person's document.
const icaoSpecimen = "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10"

func TestCheckDigitMatchesICAOExamples(t *testing.T) {
	cases := map[string]byte{"L898902C3": '6', "740812": '2', "120415": '9', "ZE184226B<<<<<": '1'}
	for data, want := range cases {
		if got, ok := CheckDigit(data); !ok || got != want {
			t.Errorf("CheckDigit(%q) = %c, want %c", data, got, want)
		}
	}
}

func TestParsesTheICAOSpecimen(t *testing.T) {
	mrz, err := ParseTD3(icaoSpecimen, mrzNow)
	if err != nil {
		t.Fatal(err)
	}
	if !mrz.ChecksPass() {
		t.Fatalf("check digits failed: %v", mrz.Failed)
	}
	if mrz.IssuingState != "UTO" || mrz.Surname != "ERIKSSON" || mrz.GivenNames != "ANNA MARIA" || mrz.Sex != "F" {
		t.Errorf("fields = %+v", mrz)
	}
	if mrz.BirthDate != time.Date(1974, 8, 12, 0, 0, 0, 0, time.UTC) {
		t.Errorf("birth date = %v", mrz.BirthDate)
	}
	if !mrz.ExpiresOn.Before(mrzNow) {
		t.Errorf("the 2012 specimen must read as expired, got %v", mrz.ExpiresOn)
	}
}

// synthetic builds a valid TD3 MRZ for an invented person with correct check
// digits, so tests don't depend on any real document.
func synthetic(t *testing.T, number, birth, expiry string) string {
	t.Helper()
	pad := func(s string, n int) string { return s + strings.Repeat("<", n-len(s)) }
	digit := func(s string) string { d, _ := CheckDigit(s); return string(d) }
	first := pad("P<UTOTESTER<<SAMPLE<PERSON", 44)
	num := pad(number, 9)
	personal := strings.Repeat("<", 14)
	head := num + digit(num) + "UTO" + birth + digit(birth) + "X" + expiry + digit(expiry) + personal + "<"
	composite := head[0:10] + head[13:20] + head[21:43]
	return first + "\n" + head + digit(composite)
}

func TestSyntheticPassportPasses(t *testing.T) {
	mrz, err := ParseTD3(synthetic(t, "X1234567", "900115", "300115"), mrzNow)
	if err != nil {
		t.Fatal(err)
	}
	if !mrz.ChecksPass() || mrz.ExpiresOn.Year() != 2030 || mrz.BirthDate.Year() != 1990 {
		t.Fatalf("mrz = %+v", mrz)
	}
	if mrz.Surname != "TESTER" || mrz.GivenNames != "SAMPLE PERSON" {
		t.Errorf("names = %q / %q", mrz.Surname, mrz.GivenNames)
	}
}

func TestTamperedFieldsFailTheirChecks(t *testing.T) {
	valid := synthetic(t, "X1234567", "900115", "300115")
	lines := strings.Split(valid, "\n")
	// Change the expiry year without updating its check digit.
	second := []byte(lines[1])
	second[21] = '4'
	mrz, err := ParseTD3(lines[0]+"\n"+string(second), mrzNow)
	if err != nil {
		t.Fatal(err)
	}
	if mrz.ChecksPass() {
		t.Fatal("an edited expiry must fail its check digit")
	}
	if !contains(mrz.Failed, "expiry_date") || !contains(mrz.Failed, "composite") {
		t.Errorf("failed = %v", mrz.Failed)
	}
}

func TestRejectsMalformedZones(t *testing.T) {
	for name, text := range map[string]string{
		"one line":     "P<UTOERIKSSON<<ANNA",
		"short line":   "P<UTO\nL898902C3",
		"not passport": strings.Replace(icaoSpecimen, "P<UTO", "I<UTO", 1),
		"bad char":     strings.Replace(icaoSpecimen, "ANNA", "AN#A", 1),
	} {
		if _, err := ParseTD3(text, mrzNow); err == nil {
			t.Errorf("%s: want an error", name)
		} else if !errors.Is(err, ErrMRZFormat) && !errors.Is(err, ErrNotTD3) {
			t.Errorf("%s: err = %v", name, err)
		}
	}
}

func TestNormalisesReaderOutput(t *testing.T) {
	messy := "\n  " + strings.ToLower(strings.Split(icaoSpecimen, "\n")[0]) + " \r\n" + strings.Split(icaoSpecimen, "\n")[1] + "\n\n"
	if mrz, err := ParseTD3(messy, mrzNow); err != nil || !mrz.ChecksPass() {
		t.Fatalf("mrz = %+v err = %v", mrz, err)
	}
}

func contains(list []string, want string) bool {
	for _, item := range list {
		if item == want {
			return true
		}
	}
	return false
}
