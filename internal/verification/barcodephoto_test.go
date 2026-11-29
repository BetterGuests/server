package verification

import (
	"bytes"
	"context"
	"errors"
	"image"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"testing"
)

func blankPhoto(t *testing.T, width, height int) []byte {
	t.Helper()
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, image.NewGray(image.Rect(0, 0, width, height))); err != nil {
		t.Fatalf("encode: %v", err)
	}
	return encoded.Bytes()
}

type fakeScanner struct {
	answers []string
	err     error
	calls   [][]string
}

func (scanner *fakeScanner) run(_ context.Context, arguments ...string) ([]byte, error) {
	scanner.calls = append(scanner.calls, arguments)
	if scanner.err != nil {
		return nil, scanner.err
	}
	if len(scanner.calls) > len(scanner.answers) {
		return nil, nil
	}
	return []byte(scanner.answers[len(scanner.calls)-1]), nil
}

func TestReadLicenseStopsAtTheFirstReadableAttempt(t *testing.T) {
	scanner := &fakeScanner{answers: []string{"", barcodeText(americanLicense()...)}}
	got, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), blankPhoto(t, 40, 20))
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	if got.Name.Last != "MORGAN" || len(scanner.calls) != 2 {
		t.Fatalf("got %+v after %d attempts", got.Name, len(scanner.calls))
	}
}

func TestReadLicenseRetriesWithASharpenedCopy(t *testing.T) {
	scanner := &fakeScanner{answers: []string{"", "", barcodeText(americanLicense()...)}}
	if _, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), blankPhoto(t, 40, 20)); err != nil {
		t.Fatalf("read: %v", err)
	}
	last := scanner.calls[len(scanner.calls)-1]
	if filepath.Base(last[len(last)-1]) != "sharpened.png" {
		t.Fatalf("got arguments %v", last)
	}
}

func TestReadLicenseAsksOnlyForTheLicenseBarcode(t *testing.T) {
	scanner := &fakeScanner{}
	_, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), blankPhoto(t, 40, 20))
	if !errors.Is(err, ErrNotLicenseBarcode) {
		t.Fatalf("got %v, want ErrNotLicenseBarcode", err)
	}
	for _, call := range scanner.calls {
		if !slices.Equal(call[:2], []string{"-format", "PDF417"}) {
			t.Fatalf("got arguments %v", call)
		}
	}
}

func TestReadLicenseReadsAccentedNames(t *testing.T) {
	scanner := &fakeScanner{answers: []string{barcodeText(
		"DAQA1234", "DCSMU\xd1OZ", "DACJOS\xc9", "DBB04091990", "DBA04092030")}}
	got, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), blankPhoto(t, 40, 20))
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	if got.Name.First != "JOSÉ" || got.Name.Last != "MUÑOZ" {
		t.Fatalf("got %+v", got.Name)
	}
}

func TestReadLicenseRefusesUnusablePhotosBeforeScanning(t *testing.T) {
	cases := map[string][]byte{
		"empty":           nil,
		"not image":       []byte("%PDF-1.7"),
		"too large":       make([]byte, maxPhotoBytes+1),
		"too many pixels": blankPhoto(t, maxPhotoPixels/100+1, 100),
	}
	for name, photo := range cases {
		t.Run(name, func(t *testing.T) {
			scanner := &fakeScanner{}
			_, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), photo)
			if !errors.Is(err, ErrUnusablePhoto) || len(scanner.calls) != 0 {
				t.Fatalf("got %v after %d attempts", err, len(scanner.calls))
			}
		})
	}
}

func TestReadLicenseReportsAScannerFailureAsItsOwnError(t *testing.T) {
	broken := errors.New("scanner is missing")
	scanner := &fakeScanner{err: broken}
	_, err := (&BarcodeReader{scan: scanner.run}).ReadLicense(context.Background(), blankPhoto(t, 40, 20))
	if !errors.Is(err, broken) || errors.Is(err, ErrNotLicenseBarcode) {
		t.Fatalf("got %v", err)
	}
}

func TestReadLicenseDecodesAGeneratedBarcode(t *testing.T) {
	writer, err := exec.LookPath("ZXingWriter")
	if err != nil {
		t.Skip("ZXingWriter is not installed")
	}
	if _, err := exec.LookPath(barcodeTool); err != nil {
		t.Skip("ZXingReader is not installed")
	}
	folder := t.TempDir()
	text, picture := filepath.Join(folder, "license.txt"), filepath.Join(folder, "license.png")
	if err := os.WriteFile(text, []byte(barcodeText(americanLicense()...)), 0o600); err != nil {
		t.Fatalf("write text: %v", err)
	}
	if output, err := exec.Command(writer, "-binary", "-scale", "3", "PDF417", text, picture).CombinedOutput(); err != nil {
		t.Skipf("this ZXingWriter cannot draw the sample: %v: %s", err, output)
	}
	photo, err := os.ReadFile(picture)
	if err != nil {
		t.Fatalf("read picture: %v", err)
	}
	got, err := NewBarcodeReader().ReadLicense(context.Background(), photo)
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	if got.DocumentNumber != "D12345678901" || got.BirthDate != "1990-04-09" {
		t.Fatalf("got %+v", got)
	}
}
