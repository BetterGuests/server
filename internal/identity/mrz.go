package identity

import (
	"errors"
	"fmt"
	"strings"
	"time"
)

// Passport machine-readable zone (ICAO Doc 9303, part 4, "TD3"): two lines of
// 44 characters. The check digits detect misreads and casual tampering. They
// don't prove a passport is genuine.

const (
	td3LineLength = 44
	filler        = '<'
)

var (
	ErrMRZFormat = errors.New("passport MRZ is not two 44-character lines")
	ErrNotTD3    = errors.New("MRZ is not a passport (TD3) zone")
)

// MRZ is the parsed zone. DocumentNumber is held in memory only while a
// session is processed and is never stored.
type MRZ struct {
	DocumentType   string
	IssuingState   string
	Surname        string
	GivenNames     string
	DocumentNumber string
	Nationality    string
	BirthDate      time.Time
	Sex            string
	ExpiresOn      time.Time
	// Failed lists the check digits that didn't match, by field name.
	Failed []string
}

// ChecksPass reports whether every check digit matched.
func (mrz MRZ) ChecksPass() bool { return len(mrz.Failed) == 0 }

// ParseTD3 parses a passport MRZ. Lines may arrive with spaces, lowercase
// letters or surrounding blank lines from a reader. Those are normalised; any
// other character is an error.
func ParseTD3(text string, now time.Time) (MRZ, error) {
	lines := mrzLines(text)
	if len(lines) != 2 || len(lines[0]) != td3LineLength || len(lines[1]) != td3LineLength {
		return MRZ{}, ErrMRZFormat
	}
	first, second := lines[0], lines[1]
	if first[0] != 'P' {
		return MRZ{}, ErrNotTD3
	}
	for _, line := range lines {
		for _, char := range line {
			if !(char == filler || (char >= 'A' && char <= 'Z') || (char >= '0' && char <= '9')) {
				return MRZ{}, fmt.Errorf("%w: unexpected character %q", ErrMRZFormat, char)
			}
		}
	}

	surname, given := mrzNames(first[5:44])
	mrz := MRZ{
		DocumentType:   trimFiller(first[0:2]),
		IssuingState:   trimFiller(first[2:5]),
		Surname:        surname,
		GivenNames:     given,
		DocumentNumber: trimFiller(second[0:9]),
		Nationality:    trimFiller(second[10:13]),
		Sex:            trimFiller(second[20:21]),
	}

	checks := []struct {
		name  string
		data  string
		digit byte
	}{
		{"document_number", second[0:9], second[9]},
		{"birth_date", second[13:19], second[19]},
		{"expiry_date", second[21:27], second[27]},
		{"composite", second[0:10] + second[13:20] + second[21:43], second[43]},
	}
	// The personal-number check digit may be '<' when that field is empty.
	if !(second[42] == filler && strings.Trim(second[28:42], "<") == "") {
		checks = append(checks, struct {
			name  string
			data  string
			digit byte
		}{"personal_number", second[28:42], second[42]})
	}
	for _, check := range checks {
		if !checkDigitMatches(check.data, check.digit) {
			mrz.Failed = append(mrz.Failed, check.name)
		}
	}

	var err error
	if mrz.BirthDate, err = mrzDate(second[13:19], now, true); err != nil {
		mrz.Failed = append(mrz.Failed, "birth_date_value")
	}
	if mrz.ExpiresOn, err = mrzDate(second[21:27], now, false); err != nil {
		mrz.Failed = append(mrz.Failed, "expiry_date_value")
	}
	return mrz, nil
}

func mrzLines(text string) []string {
	var lines []string
	for _, line := range strings.Split(strings.ReplaceAll(text, "\r", ""), "\n") {
		line = strings.ToUpper(strings.ReplaceAll(strings.TrimSpace(line), " ", ""))
		if line != "" {
			lines = append(lines, line)
		}
	}
	return lines
}

func trimFiller(value string) string { return strings.Trim(value, string(filler)) }

func mrzNames(field string) (surname, given string) {
	parts := strings.SplitN(field, "<<", 2)
	surname = strings.ReplaceAll(trimFiller(parts[0]), "<", " ")
	if len(parts) == 2 {
		given = strings.Join(strings.Fields(strings.ReplaceAll(parts[1], "<", " ")), " ")
	}
	return surname, given
}

// CheckDigit computes the ICAO 9303 check digit: weights 7, 3, 1 repeating;
// digits are their value, A–Z are 10–35, and the filler '<' is 0.
func CheckDigit(data string) (byte, bool) {
	weights := [3]int{7, 3, 1}
	sum := 0
	for index, char := range data {
		var value int
		switch {
		case char >= '0' && char <= '9':
			value = int(char - '0')
		case char >= 'A' && char <= 'Z':
			value = int(char-'A') + 10
		case char == filler:
			value = 0
		default:
			return 0, false
		}
		sum += value * weights[index%3]
	}
	return byte('0' + sum%10), true
}

func checkDigitMatches(data string, digit byte) bool {
	expected, ok := CheckDigit(data)
	if !ok {
		return false
	}
	if digit == filler {
		digit = '0'
	}
	return expected == digit
}

// mrzDate reads YYMMDD. Birth dates take the latest century that isn't in the
// future. Expiry dates are always 20YY (a passport's validity is at most 10
// years).
func mrzDate(value string, now time.Time, birth bool) (time.Time, error) {
	parsed, err := time.Parse("060102", value)
	if err != nil {
		return time.Time{}, err
	}
	year := parsed.Year()%100 + 2000
	if birth && year > now.Year() {
		year -= 100
	}
	return time.Date(year, parsed.Month(), parsed.Day(), 0, 0, 0, 0, time.UTC), nil
}
