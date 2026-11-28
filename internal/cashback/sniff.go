package cashback

import "bytes"

const (
	sniffBytes         = 16
	unknownContentType = "application/octet-stream"
)

var heifBrands = [][]byte{
	[]byte("heic"), []byte("heix"), []byte("hevc"), []byte("hevx"),
	[]byte("heim"), []byte("heis"), []byte("mif1"), []byte("msf1"),
}

// contentMatches reports whether a file's first bytes look like the content
// type its uploader declared. Only the types the app accepts are recognised.
func contentMatches(head []byte, contentType string) bool {
	switch contentType {
	case "image/jpeg":
		return bytes.HasPrefix(head, []byte{0xFF, 0xD8, 0xFF})
	case "image/png":
		return bytes.HasPrefix(head, []byte{0x89, 'P', 'N', 'G', '\r', '\n', 0x1A, '\n'})
	case "image/webp":
		return len(head) >= 12 && bytes.Equal(head[0:4], []byte("RIFF")) && bytes.Equal(head[8:12], []byte("WEBP"))
	case "image/heic", "image/heif":
		if len(head) < 12 || !bytes.Equal(head[4:8], []byte("ftyp")) {
			return false
		}
		for _, brand := range heifBrands {
			if bytes.Equal(head[8:12], brand) {
				return true
			}
		}
		return false
	case "application/pdf":
		return bytes.HasPrefix(head, []byte("%PDF-"))
	default:
		return false
	}
}
