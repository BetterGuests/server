package objectstore

import "testing"

func TestContentMatches(t *testing.T) {
	cases := []struct {
		name        string
		head        []byte
		contentType string
		want        bool
	}{
		{"jpeg", []byte{0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10}, "image/jpeg", true},
		{"png", []byte("\x89PNG\r\n\x1a\n\x00\x00"), "image/png", true},
		{"webp", []byte("RIFF\x24\x00\x00\x00WEBPVP8 "), "image/webp", true},
		{"heic", []byte("\x00\x00\x00\x18ftypheic\x00\x00"), "image/heic", true},
		{"pdf", []byte("%PDF-1.7\n"), "application/pdf", true},
		{"text labeled jpeg", []byte("test"), "image/jpeg", false},
		{"html labeled png", []byte("<html><script>"), "image/png", false},
		{"jpeg labeled pdf", []byte{0xFF, 0xD8, 0xFF}, "application/pdf", false},
		{"riff but not webp", []byte("RIFF\x24\x00\x00\x00WAVEfmt "), "image/webp", false},
		{"unknown brand heic", []byte("\x00\x00\x00\x18ftypisom\x00\x00"), "image/heic", false},
		{"empty", nil, "image/jpeg", false},
		{"svg type never allowed", []byte("<svg"), "image/svg+xml", false},
	}
	for _, tc := range cases {
		if got := contentMatches(tc.head, tc.contentType); got != tc.want {
			t.Errorf("%s: contentMatches = %v, want %v", tc.name, got, tc.want)
		}
	}
}
