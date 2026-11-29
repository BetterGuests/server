package verification

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"image"
	"image/color"
	_ "image/jpeg"
	"image/png"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	barcodeTool     = "ZXingReader"
	barcodeDeadline = 30 * time.Second
	maxPhotoBytes   = 10 << 20
	maxPhotoPixels  = 24_000_000
	sharpenRadius   = 2
	sharpenAmount   = 0.8
)

var ErrUnusablePhoto = errors.New("send a JPEG or PNG photo under 10 MB and 24 megapixels")

type BarcodeReader struct {
	scan func(ctx context.Context, arguments ...string) ([]byte, error)
}

func NewBarcodeReader() *BarcodeReader {
	return &BarcodeReader{scan: runBarcodeTool}
}

func runBarcodeTool(ctx context.Context, arguments ...string) ([]byte, error) {
	var stderr bytes.Buffer
	command := exec.CommandContext(ctx, barcodeTool, arguments...)
	command.Stderr = &stderr
	output, err := command.Output()
	if err != nil {
		return nil, fmt.Errorf("%s: %w: %s", barcodeTool, err, strings.TrimSpace(stderr.String()))
	}
	return output, nil
}

func (reader *BarcodeReader) ReadLicense(ctx context.Context, photo []byte) (LicenseBarcode, error) {
	extension, err := usablePhotoType(photo)
	if err != nil {
		return LicenseBarcode{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, barcodeDeadline)
	defer cancel()
	folder, err := os.MkdirTemp("", "barcode-")
	if err != nil {
		return LicenseBarcode{}, fmt.Errorf("make scratch folder: %w", err)
	}
	defer func() { _ = os.RemoveAll(folder) }()

	original := filepath.Join(folder, "photo."+extension)
	if err := os.WriteFile(original, photo, 0o600); err != nil {
		return LicenseBarcode{}, fmt.Errorf("write photo: %w", err)
	}
	license, err := reader.readFile(ctx, original)
	if !errors.Is(err, ErrNotLicenseBarcode) {
		return license, err
	}
	sharpened := filepath.Join(folder, "sharpened.png")
	if err := writeSharpened(sharpened, photo); err != nil {
		return LicenseBarcode{}, err
	}
	return reader.readFile(ctx, sharpened)
}

func (reader *BarcodeReader) readFile(ctx context.Context, path string) (LicenseBarcode, error) {
	for _, binarizer := range []string{"local", "global"} {
		output, err := reader.scan(ctx, "-format", "PDF417", "-binarizer", binarizer, "-bytes", path)
		if err != nil {
			return LicenseBarcode{}, fmt.Errorf("scan barcode: %w", err)
		}
		license, err := parseLicenseBarcode(utf8Text(output))
		if !errors.Is(err, ErrNotLicenseBarcode) {
			return license, err
		}
	}
	return LicenseBarcode{}, ErrNotLicenseBarcode
}

func usablePhotoType(photo []byte) (string, error) {
	if len(photo) > maxPhotoBytes {
		return "", ErrUnusablePhoto
	}
	config, format, err := image.DecodeConfig(bytes.NewReader(photo))
	if err != nil || (format != "jpeg" && format != "png") || config.Width*config.Height > maxPhotoPixels {
		return "", ErrUnusablePhoto
	}
	return format, nil
}

func writeSharpened(path string, photo []byte) error {
	source, _, err := image.Decode(bytes.NewReader(photo))
	if err != nil {
		return fmt.Errorf("%w: %v", ErrUnusablePhoto, err)
	}
	file, err := os.OpenFile(path, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0o600)
	if err != nil {
		return fmt.Errorf("create sharpened photo: %w", err)
	}
	encoder := png.Encoder{CompressionLevel: png.BestSpeed}
	if err := errors.Join(encoder.Encode(file, sharpenedGray(source)), file.Close()); err != nil {
		return fmt.Errorf("write sharpened photo: %w", err)
	}
	return nil
}

func sharpenedGray(source image.Image) *image.Gray {
	bounds := source.Bounds()
	gray := image.NewGray(image.Rect(0, 0, bounds.Dx(), bounds.Dy()))
	for y := range bounds.Dy() {
		for x := range bounds.Dx() {
			gray.Set(x, y, color.GrayModel.Convert(source.At(bounds.Min.X+x, bounds.Min.Y+y)))
		}
	}
	sharp := image.NewGray(gray.Rect)
	for y := range bounds.Dy() {
		for x := range bounds.Dx() {
			value := float64(gray.GrayAt(x, y).Y)
			value += sharpenAmount * (value - neighbourhoodMean(gray, x, y))
			sharp.SetGray(x, y, color.Gray{Y: uint8(min(max(value, 0), 255) + 0.5)})
		}
	}
	return sharp
}

func neighbourhoodMean(gray *image.Gray, x, y int) float64 {
	area := image.Rect(x-sharpenRadius, y-sharpenRadius, x+sharpenRadius+1, y+sharpenRadius+1).Intersect(gray.Rect)
	sum := 0
	for row := area.Min.Y; row < area.Max.Y; row++ {
		start := gray.PixOffset(area.Min.X, row)
		for _, value := range gray.Pix[start : start+area.Dx()] {
			sum += int(value)
		}
	}
	return float64(sum) / float64(area.Dx()*area.Dy())
}

func utf8Text(raw []byte) string {
	if utf8.Valid(raw) {
		return string(raw)
	}
	latin := make([]rune, len(raw))
	for index, value := range raw {
		latin[index] = rune(value)
	}
	return string(latin)
}
