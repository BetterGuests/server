package photoclean

import "errors"

var (
	ErrAnimated   = errors.New("animated images are not accepted")
	ErrUnreadable = errors.New("the image could not be read")
)

const (
	markerPrefix          = 0xff
	markerStartOfImage    = 0xd8
	markerEndOfImage      = 0xd9
	markerStartOfScan     = 0xda
	markerFirstRestart    = 0xd0
	markerTemporary       = 0x01
	markerApplication0    = 0xe0
	markerApplication1    = 0xe1
	markerApplication2    = 0xe2
	markerApplication14   = 0xee
	markerLastApplication = 0xef
	markerComment         = 0xfe

	orientationTag     = 0x0112
	shortType          = 3
	uprightOrientation = 1
	lastOrientation    = 8
	tiffHeaderBytes    = 8
	tiffEntryBytes     = 12

	pngChunkOverhead = 12
	webpHeaderBytes  = 12
	webpChunkHeader  = 8
	webpAnimationBit = 0x02
	webpXMPBit       = 0x04
	webpExifBit      = 0x08
)

var (
	jpegSignature = []byte{markerPrefix, markerStartOfImage, markerPrefix}
	pngSignature  = []byte("\x89PNG\r\n\x1a\n")
	exifHeader    = []byte("Exif\x00\x00")
	profileHeader = []byte("ICC_PROFILE\x00")

	keptPNGChunks = map[string]bool{
		"IHDR": true, "PLTE": true, "IDAT": true, "IEND": true, "tRNS": true, "gAMA": true,
		"cHRM": true, "sRGB": true, "iCCP": true, "sBIT": true, "bKGD": true, "pHYs": true, "cICP": true,
	}
	animationPNGChunks = map[string]bool{"acTL": true, "fcTL": true, "fdAT": true}
	keptWebPChunks     = map[string]bool{"VP8 ": true, "VP8L": true, "VP8X": true, "ALPH": true, "ICCP": true}
	animationWebP      = map[string]bool{"ANIM": true, "ANMF": true}
)
