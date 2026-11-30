package identity

import (
	"bytes"
	"errors"
	"hash/crc32"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"testing"
)

func checkerboard(width, height, cell int, light, dark uint8) *image.Gray {
	img := image.NewGray(image.Rect(0, 0, width, height))
	for y := 0; y < height; y++ {
		for x := 0; x < width; x++ {
			if (x/cell+y/cell)%2 == 0 {
				img.SetGray(x, y, color.Gray{Y: light})
			} else {
				img.SetGray(x, y, color.Gray{Y: dark})
			}
		}
	}
	return img
}

func encodeJPEG(t *testing.T, img image.Image) []byte {
	t.Helper()
	var buf bytes.Buffer
	if err := jpeg.Encode(&buf, img, &jpeg.Options{Quality: 92}); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

func TestAcceptsASharpWellLitPhotoAndReencodes(t *testing.T) {
	original := encodeJPEG(t, checkerboard(1200, 800, 6, 220, 40))
	// Append bytes after the JPEG end marker, as a smuggled payload would.
	tainted := append(append([]byte{}, original...), []byte("<?php system($_GET['x']); ?>")...)
	accepted, err := Accept(tainted)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(accepted.JPEG, []byte("<?php")) {
		t.Error("re-encoding must drop trailing payloads")
	}
	if len(accepted.Quality.Problems) != 0 {
		t.Errorf("problems = %v (quality %+v)", accepted.Quality.Problems, accepted.Quality)
	}
}

func TestFlagsBlurGlareAndDarkness(t *testing.T) {
	flat := image.NewGray(image.Rect(0, 0, 1000, 700))
	for i := range flat.Pix {
		flat.Pix[i] = 30
	}
	got, err := Accept(encodeJPEG(t, flat))
	if err != nil {
		t.Fatal(err)
	}
	if !contains(got.Quality.Problems, "blurry") || !contains(got.Quality.Problems, "too_dark") {
		t.Errorf("flat dark image problems = %v", got.Quality.Problems)
	}
	white := image.NewGray(image.Rect(0, 0, 1000, 700))
	for i := range white.Pix {
		white.Pix[i] = 255
	}
	got, err = Accept(encodeJPEG(t, white))
	if err != nil {
		t.Fatal(err)
	}
	if !contains(got.Quality.Problems, "glare") {
		t.Errorf("white image problems = %v", got.Quality.Problems)
	}
}

func TestRefusesHostileUploads(t *testing.T) {
	var smallPNG bytes.Buffer
	_ = png.Encode(&smallPNG, checkerboard(200, 120, 4, 200, 20))
	// A valid PNG header claiming 50,000 × 50,000 pixels, with no pixel data:
	// it must be refused from the header alone, before any decoding.
	ihdr := []byte{'I', 'H', 'D', 'R', 0, 0, 0xC3, 0x50, 0, 0, 0xC3, 0x50, 8, 0, 0, 0, 0}
	crc := crc32.ChecksumIEEE(ihdr)
	bomb := append([]byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1A, '\n', 0, 0, 0, 13}, ihdr...)
	bomb = append(bomb, byte(crc>>24), byte(crc>>16), byte(crc>>8), byte(crc))
	bomb = append(bomb, make([]byte, 64)...)

	cases := []struct {
		name string
		data []byte
		want error
	}{
		{"too large", make([]byte, MaxUploadBytes+1), ErrUploadTooLarge},
		{"html labelled as image", []byte("<html><script>alert(1)</script></html>"), ErrUnsupportedImage},
		{"pdf", []byte("%PDF-1.7\n..."), ErrUnsupportedImage},
		{"svg", []byte(`<svg xmlns="http://www.w3.org/2000/svg"/>`), ErrUnsupportedImage},
		{"too small to read", smallPNG.Bytes(), ErrImageDimensions},
		{"decompression bomb", bomb, ErrImageDimensions},
		{"truncated jpeg", []byte{0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, 'J', 'F', 'I', 'F'}, ErrImageCorrupt},
	}
	for _, tc := range cases {
		if _, err := Accept(tc.data); !errors.Is(err, tc.want) {
			t.Errorf("%s: err = %v, want %v", tc.name, err, tc.want)
		}
	}
}
