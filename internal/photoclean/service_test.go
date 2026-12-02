package photoclean

import (
	"bytes"
	"encoding/binary"
	"errors"
	"image"
	"image/jpeg"
	"image/png"
	"slices"
	"testing"
)

const location = "GPS 35.9606N 83.9207W"

func picture() image.Image {
	return image.NewRGBA(image.Rect(0, 0, 8, 6))
}

func encodedJPEG(t *testing.T) []byte {
	t.Helper()
	var buffer bytes.Buffer
	if err := jpeg.Encode(&buffer, picture(), nil); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func segment(marker byte, body []byte) []byte {
	header := binary.BigEndian.AppendUint16([]byte{markerPrefix, marker}, uint16(len(body)+2))
	return append(header, body...)
}

func TestAJPEGLosesItsLocationCommentsAndTrailingFiles(t *testing.T) {
	plain := encodedJPEG(t)
	exif := slices.Concat(exifHeader, orientationOnly(uprightOrientation), []byte(location))
	tagged := slices.Concat(plain[:2],
		segment(markerApplication1, exif),
		segment(markerApplication1, []byte("http://ns.adobe.com/xap/1.0/\x00"+location)),
		segment(markerComment, []byte(location)),
		plain[2:], []byte(location))
	cleaned, err := Clean(tagged)
	if err != nil || bytes.Contains(cleaned, []byte(location)) {
		t.Fatalf("location kept: %v", err)
	}
	if _, err := jpeg.Decode(bytes.NewReader(cleaned)); err != nil {
		t.Fatalf("the cleaned photo no longer opens: %v", err)
	}
	again, err := Clean(cleaned)
	if err != nil || !bytes.Equal(again, cleaned) {
		t.Fatalf("cleaning twice changed the photo: %v", err)
	}
}

func TestATurnedJPEGStaysTurnedWithNothingElse(t *testing.T) {
	plain := encodedJPEG(t)
	exif := slices.Concat(exifHeader, orientationOnly(6), []byte(location))
	cleaned, err := Clean(slices.Concat(plain[:2], segment(markerApplication1, exif), plain[2:]))
	if err != nil || bytes.Contains(cleaned, []byte(location)) {
		t.Fatalf("location kept: %v", err)
	}
	at := bytes.Index(cleaned, exifHeader)
	if at < 0 || orientationIn(cleaned[at+len(exifHeader):], uprightOrientation) != 6 {
		t.Fatal("orientation lost")
	}
}

func pngChunk(kind string, body []byte) []byte {
	chunk := binary.BigEndian.AppendUint32(nil, uint32(len(body)))
	chunk = append(append(chunk, kind...), body...)
	return append(chunk, 0, 0, 0, 0)
}

func encodedPNG(t *testing.T) []byte {
	t.Helper()
	var buffer bytes.Buffer
	if err := png.Encode(&buffer, picture()); err != nil {
		t.Fatal(err)
	}
	return buffer.Bytes()
}

func TestAPNGLosesItsTextAndRefusesAnimation(t *testing.T) {
	plain := encodedPNG(t)
	afterHeader := len(pngSignature) + pngChunkOverhead + 13
	with := func(extra []byte) []byte { return slices.Concat(plain[:afterHeader], extra, plain[afterHeader:]) }
	cleaned, err := Clean(with(slices.Concat(pngChunk("eXIf", []byte(location)), pngChunk("tEXt", []byte(location)))))
	if err != nil || !bytes.Equal(cleaned, plain) {
		t.Fatalf("metadata kept: %v", err)
	}
	if _, err := Clean(with(pngChunk("acTL", make([]byte, 8)))); !errors.Is(err, ErrAnimated) {
		t.Fatalf("animated PNG: %v", err)
	}
}

func webp(chunks ...[]byte) []byte {
	body := slices.Concat(chunks...)
	file := binary.LittleEndian.AppendUint32([]byte("RIFF"), uint32(len(body)+4))
	return slices.Concat(file, []byte("WEBP"), body)
}

func TestAWebPLosesItsLocationAndRefusesAnimation(t *testing.T) {
	flags := func(bits byte) []byte { return webpChunk("VP8X", append([]byte{bits}, make([]byte, 9)...)) }
	frame := webpChunk("VP8 ", []byte("frame"))
	cleaned, err := Clean(append(webp(flags(webpExifBit|webpXMPBit), frame,
		webpChunk("EXIF", []byte(location)), webpChunk("XMP ", []byte(location))), location...))
	if err != nil || !bytes.Equal(cleaned, webp(flags(0), frame)) {
		t.Fatalf("metadata kept: %v %q", err, cleaned)
	}
	for name, animated := range map[string][]byte{
		"flag":  webp(flags(webpAnimationBit), frame),
		"frame": webp(frame, webpChunk("ANMF", []byte("later"))),
	} {
		if _, err := Clean(animated); !errors.Is(err, ErrAnimated) {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func TestBrokenAndUnknownFilesAreRefused(t *testing.T) {
	for name, data := range map[string][]byte{
		"empty":         nil,
		"text":          []byte("not a photo"),
		"cut jpeg":      encodedJPEG(t)[:20],
		"cut png":       encodedPNG(t)[:30],
		"empty webp":    webp(),
		"lying lengths": webp([]byte("VP8 \xff\xff\xff\x7f")),
	} {
		if _, err := Clean(data); !errors.Is(err, ErrUnreadable) {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func FuzzCleanNeverPanics(f *testing.F) {
	f.Add([]byte{markerPrefix, markerStartOfImage, markerPrefix, markerStartOfScan, 0, 2})
	f.Add(webp(webpChunk("VP8 ", []byte("x"))))
	f.Add(slices.Concat(pngSignature, pngChunk("IDAT", nil), pngChunk("IEND", nil)))
	f.Fuzz(func(_ *testing.T, data []byte) { _, _ = Clean(data) })
}
