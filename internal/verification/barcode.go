package verification

import (
	"errors"
	"fmt"
	"regexp"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	maxBarcodeBytes        = 4 << 10
	barcodeFileType        = "ANSI "
	canadaCountryCode      = "CAN"
	americanBarcodeDate    = "01022006"
	canadianBarcodeDate    = "20060102"
	barcodeElementIDLength = 3
	maxNamePartLength      = 200
	birthDateLayout        = "2006-01-02"
)

var ErrNotLicenseBarcode = errors.New("this is not a complete driver's license barcode")

var firstBarcodeElement = regexp.MustCompile(`(?:DL|ID)(D[A-Z]{2}.*)$`)

type LicenseBarcode struct {
	Name           IDName
	BirthDate      string
	ExpiresOn      string
	DocumentNumber string
	Jurisdiction   string
	Country        string
}

func parseLicenseBarcode(text string) (LicenseBarcode, error) {
	if len(text) > maxBarcodeBytes || !strings.HasPrefix(text, "@") || !strings.Contains(text, barcodeFileType) {
		return LicenseBarcode{}, ErrNotLicenseBarcode
	}
	elements := barcodeElements(text)
	license := LicenseBarcode{
		Name:           barcodeName(elements),
		DocumentNumber: elements["DAQ"],
		Jurisdiction:   elements["DAJ"],
		Country:        elements["DCG"],
	}
	layout := americanBarcodeDate
	if license.Country == canadaCountryCode {
		layout = canadianBarcodeDate
	}
	var bornErr, expiryErr error
	license.BirthDate, bornErr = isoDate(layout, elements["DBB"])
	license.ExpiresOn, expiryErr = isoDate(layout, elements["DBA"])
	if err := errors.Join(bornErr, expiryErr); err != nil {
		return LicenseBarcode{}, fmt.Errorf("%w: %v", ErrNotLicenseBarcode, err)
	}
	if license.DocumentNumber == "" || license.Name.First == "" || license.Name.Last == "" {
		return LicenseBarcode{}, ErrNotLicenseBarcode
	}
	return license, nil
}

func barcodeElements(text string) map[string]string {
	elements := map[string]string{}
	for _, line := range strings.FieldsFunc(text, func(r rune) bool { return r == '\n' || r == '\r' }) {
		if match := firstBarcodeElement.FindStringSubmatch(line); match != nil && strings.HasPrefix(line, barcodeFileType) {
			line = match[1]
		}
		if len(line) <= barcodeElementIDLength {
			continue
		}
		id, value := line[:barcodeElementIDLength], barcodeValue(line[barcodeElementIDLength:])
		if _, seen := elements[id]; !seen {
			elements[id] = value
		}
	}
	return elements
}

func namePart(value string) string {
	trimmed := strings.TrimSpace(value)
	if utf8.RuneCountInString(trimmed) > maxNamePartLength {
		return ""
	}
	return trimmed
}

func barcodeValue(raw string) string {
	value := namePart(raw)
	if value == "NONE" || value == "UNAVL" {
		return ""
	}
	return value
}

func barcodeName(elements map[string]string) IDName {
	name := IDName{First: elements["DAC"], Middle: elements["DAD"], Last: elements["DCS"], Suffix: elements["DCU"]}
	if name.First == "" {
		first, middle, _ := strings.Cut(elements["DCT"], ",")
		name.First = strings.TrimSpace(first)
		if name.Middle == "" {
			name.Middle = strings.TrimSpace(middle)
		}
	}
	if name.Last != "" {
		return name
	}
	parts := strings.Split(elements["DAA"], ",")
	for len(parts) < 3 {
		parts = append(parts, "")
	}
	return IDName{First: strings.TrimSpace(parts[1]), Middle: strings.TrimSpace(parts[2]), Last: strings.TrimSpace(parts[0])}
}

func isoDate(layout, value string) (string, error) {
	parsed, err := time.Parse(layout, value)
	if err != nil {
		return "", errors.New("unreadable date")
	}
	return parsed.Format(birthDateLayout), nil
}

func (license LicenseBarcode) expired(at time.Time) bool {
	lastDay, err := time.Parse(birthDateLayout, license.ExpiresOn)
	return err != nil || !at.Before(lastDay.AddDate(0, 0, 1))
}
