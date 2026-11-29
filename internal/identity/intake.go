package identity

import (
	"bytes"
	"errors"
	"fmt"
	"image"
	"image/jpeg"
	_ "image/png" // PNG uploads are accepted and re-encoded as JPEG.
)

// Document image intake. Every upload is treated as hostile:
//   - size is capped before reading the body (MaxUploadBytes);
//   - the file signature must be JPEG or PNG (the declared type is ignored);
//   - dimensions are read from the header first, and anything too large or
//     too small is refused before full decoding (decompression-bomb guard);
//   - the image is fully decoded and re-encoded as a fresh JPEG, which drops
//     EXIF (GPS, device details) and any trailing or embedded payloads.
const (
	MaxUploadBytes   = 12 << 20 // 12 MiB, phone photos at full resolution
	maxPixels        = 40_000_000
	maxSide          = 10_000
	minShortSide     = 600 // smaller can't carry a readable MRZ or barcode
	reencodeQuality  = 90
	sampleStep       = 4 // quality signals use every 4th pixel
	glareLuma        = 250
	darkMeanLuma     = 60
	maxGlareFraction = 0.08
	minSharpness     = 40.0
)

var (
	ErrUploadTooLarge   = errors.New("the photo is larger than 12 MB")
	ErrUnsupportedImage = errors.New("only JPEG or PNG photos are accepted")
	ErrImageDimensions  = errors.New("the photo is too small or too large to read")
	ErrImageCorrupt     = errors.New("the photo couldn't be read")
)

// Quality holds capture signals shown to the user and to reviewers. They're
// hints, never grounds for approval.
type Quality struct {
	Width, Height int
	Sharpness     float64 // variance of a Laplacian over luma; low = blurry
	GlareFraction float64 // share of near-white pixels
	MeanLuma      float64
	Problems      []string // "blurry", "glare", "too_dark"
}

// Accepted is a cleaned image ready for storage and processing.
type Accepted struct {
	JPEG    []byte
	Quality Quality
}

// Accept validates and re-encodes an uploaded document photo.
func Accept(data []byte) (Accepted, error) {
	if len(data) > MaxUploadBytes {
		return Accepted{}, ErrUploadTooLarge
	}
	if !isJPEG(data) && !isPNG(data) {
		return Accepted{}, ErrUnsupportedImage
	}
	config, format, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || (format != "jpeg" && format != "png") {
		return Accepted{}, ErrImageCorrupt
	}
	if config.Width <= 0 || config.Height <= 0 || config.Width > maxSide || config.Height > maxSide ||
		config.Width*config.Height > maxPixels || min(config.Width, config.Height) < minShortSide {
		return Accepted{}, ErrImageDimensions
	}
	decoded, _, err := image.Decode(bytes.NewReader(data))
	if err != nil {
		return Accepted{}, ErrImageCorrupt
	}
	var out bytes.Buffer
	if err := jpeg.Encode(&out, decoded, &jpeg.Options{Quality: reencodeQuality}); err != nil {
		return Accepted{}, fmt.Errorf("re-encode: %w", err)
	}
	return Accepted{JPEG: out.Bytes(), Quality: measure(decoded)}, nil
}

func isJPEG(data []byte) bool {
	return len(data) > 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF
}

func isPNG(data []byte) bool {
	return len(data) > 8 && bytes.Equal(data[:8], []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1A, '\n'})
}

func luma(img image.Image, x, y int) float64 {
	r, g, b, _ := img.At(x, y).RGBA()
	return (0.299*float64(r) + 0.587*float64(g) + 0.114*float64(b)) / 257
}

func measure(img image.Image) Quality {
	bounds := img.Bounds()
	quality := Quality{Width: bounds.Dx(), Height: bounds.Dy()}
	var sum, lapSum, lapSq float64
	var count, glare, lapCount int
	for y := bounds.Min.Y + sampleStep; y < bounds.Max.Y-sampleStep; y += sampleStep {
		for x := bounds.Min.X + sampleStep; x < bounds.Max.X-sampleStep; x += sampleStep {
			center := luma(img, x, y)
			sum += center
			count++
			if center >= glareLuma {
				glare++
			}
			lap := luma(img, x-sampleStep, y) + luma(img, x+sampleStep, y) + luma(img, x, y-sampleStep) + luma(img, x, y+sampleStep) - 4*center
			lapSum += lap
			lapSq += lap * lap
			lapCount++
		}
	}
	if count == 0 || lapCount == 0 {
		quality.Problems = append(quality.Problems, "unreadable")
		return quality
	}
	quality.MeanLuma = sum / float64(count)
	quality.GlareFraction = float64(glare) / float64(count)
	mean := lapSum / float64(lapCount)
	quality.Sharpness = lapSq/float64(lapCount) - mean*mean
	if quality.Sharpness < minSharpness {
		quality.Problems = append(quality.Problems, "blurry")
	}
	if quality.GlareFraction > maxGlareFraction {
		quality.Problems = append(quality.Problems, "glare")
	}
	if quality.MeanLuma < darkMeanLuma {
		quality.Problems = append(quality.Problems, "too_dark")
	}
	return quality
}
