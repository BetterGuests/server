package identity

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"image"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/verification"
)

// DocumentReader reads document photos locally, inside this service. Nothing
// is sent to a third party. Licenses and state IDs: Jason's PDF417 reader
// (ZXingReader + AAMVA parser). Passports: the MRZ band, cropped from the
// bottom of the page and read with Tesseract restricted to the MRZ alphabet,
// then checked with ICAO 9303 check digits. Neither looks at a face.
type DocumentReader struct {
	licenses *verification.BarcodeReader
	run      func(ctx context.Context, name string, arguments ...string) ([]byte, error)
	now      func() time.Time
}

const (
	mrzTool       = "tesseract"
	mrzDeadline   = 30 * time.Second
	mrzBandShare  = 0.28 // the MRZ sits in the bottom ~quarter of the data page
	mrzAlphabet   = "ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789<"
	isoDateLayout = "2006-01-02"
	// maxMRZBandWidth caps the upscaled band so a huge photo can't make a huge
	// temporary image.
	maxMRZBandWidth = 6000
	maxReaderBytes  = MaxUploadBytes
)

func NewDocumentReader() *DocumentReader {
	return &DocumentReader{licenses: verification.NewBarcodeReader(), run: runTool, now: time.Now}
}

func runTool(ctx context.Context, name string, arguments ...string) ([]byte, error) {
	var stderr bytes.Buffer
	command := exec.CommandContext(ctx, name, arguments...)
	command.Stderr = &stderr
	output, err := command.Output()
	if err != nil {
		// stderr can echo text read from the document, so it isn't included.
		return nil, fmt.Errorf("%s failed: %w", name, err)
	}
	return output, nil
}

func (reader *DocumentReader) ReadLicense(ctx context.Context, back []byte) (LicenseFacts, error) {
	if len(back) == 0 || len(back) > maxReaderBytes {
		return LicenseFacts{}, ErrUnreadable
	}
	license, err := reader.licenses.ReadLicense(ctx, back)
	if errors.Is(err, verification.ErrNotLicenseBarcode) || errors.Is(err, verification.ErrUnusablePhoto) {
		return LicenseFacts{}, ErrUnreadable
	}
	if err != nil {
		return LicenseFacts{}, err
	}
	facts := LicenseFacts{Read: true, Jurisdiction: license.Jurisdiction, Country: license.Country,
		Name: NameParts{First: license.Name.First, Middle: license.Name.Middle, Last: license.Name.Last, Suffix: license.Name.Suffix}}
	facts.BirthDate, _ = time.Parse(isoDateLayout, license.BirthDate)
	facts.ExpiresOn, _ = time.Parse(isoDateLayout, license.ExpiresOn)
	return facts, nil
}

func (reader *DocumentReader) ReadPassport(ctx context.Context, page []byte) (PassportFacts, error) {
	if len(page) == 0 || len(page) > maxReaderBytes {
		return PassportFacts{}, ErrUnreadable
	}
	band, err := mrzBand(page)
	if err != nil {
		return PassportFacts{}, ErrUnreadable
	}
	ctx, cancel := context.WithTimeout(ctx, mrzDeadline)
	defer cancel()
	folder, err := os.MkdirTemp("", "mrz-")
	if err != nil {
		return PassportFacts{}, fmt.Errorf("scratch folder: %w", err)
	}
	defer func() { _ = os.RemoveAll(folder) }()
	path := filepath.Join(folder, "band.png")
	if err := os.WriteFile(path, band, 0o600); err != nil {
		return PassportFacts{}, fmt.Errorf("write band: %w", err)
	}
	output, err := reader.run(ctx, mrzTool, path, "-", "--psm", "6", "--dpi", "300", "-l", "eng",
		"-c", "tessedit_char_whitelist="+mrzAlphabet, "-c", "load_system_dawg=0", "-c", "load_freq_dawg=0")
	if err != nil {
		return PassportFacts{}, err
	}
	mrz, err := ParseTD3(repairMRZ(string(output)), reader.now())
	if err != nil {
		return PassportFacts{}, ErrUnreadable
	}
	return PassportFacts{Read: true, MRZ: mrz}, nil
}

// mrzBand crops the bottom of the page, converts it to grayscale and scales
// it up 2x (Tesseract reads the small MRZ glyphs better; tested on the
// synthetic passport in testdata). Nothing outside the band is passed on.
func mrzBand(page []byte) ([]byte, error) {
	decoded, _, err := image.Decode(bytes.NewReader(page))
	if err != nil {
		return nil, err
	}
	bounds := decoded.Bounds()
	top := bounds.Max.Y - int(float64(bounds.Dy())*mrzBandShare)
	crop := image.Rect(bounds.Min.X, top, bounds.Max.X, bounds.Max.Y)
	scale := 2
	if crop.Dx()*scale > maxMRZBandWidth {
		scale = 1
	}
	gray := image.NewGray(image.Rect(0, 0, crop.Dx()*scale, crop.Dy()*scale))
	for y := 0; y < gray.Bounds().Dy(); y++ {
		for x := 0; x < gray.Bounds().Dx(); x++ {
			gray.Set(x, y, decoded.At(crop.Min.X+x/scale, crop.Min.Y+y/scale))
		}
	}
	var out bytes.Buffer
	if err := png.Encode(&out, gray); err != nil {
		return nil, err
	}
	return out.Bytes(), nil
}
