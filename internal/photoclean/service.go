package photoclean

import (
	"bytes"
	"encoding/binary"
	"slices"
)

func Clean(data []byte) ([]byte, error) {
	switch {
	case bytes.HasPrefix(data, jpegSignature):
		return cleanJPEG(data)
	case bytes.HasPrefix(data, pngSignature):
		return cleanPNG(data)
	case len(data) >= webpHeaderBytes && string(data[:4]) == "RIFF" && string(data[8:12]) == "WEBP":
		return cleanWebP(data)
	}
	return nil, ErrUnreadable
}

func cleanJPEG(data []byte) ([]byte, error) {
	var kept []byte
	orientation := uint16(uprightOrientation)
	scanned := false
	for at := 2; ; {
		if at+1 >= len(data) {
			break
		}
		if data[at] != markerPrefix {
			return nil, ErrUnreadable
		}
		marker := data[at+1]
		switch {
		case marker == markerPrefix:
			at++
			continue
		case marker == markerEndOfImage:
			if !scanned {
				return nil, ErrUnreadable
			}
			return assembleJPEG(orientation, append(kept, markerPrefix, markerEndOfImage)), nil
		case marker == markerTemporary || (marker >= markerFirstRestart && marker < markerStartOfImage):
			kept = append(kept, data[at:at+2]...)
			at += 2
			continue
		}
		if at+4 > len(data) {
			return nil, ErrUnreadable
		}
		end := at + 2 + int(binary.BigEndian.Uint16(data[at+2:]))
		if end < at+4 || end > len(data) {
			return nil, ErrUnreadable
		}
		body := data[at+4 : end]
		if tiff, found := bytes.CutPrefix(body, exifHeader); found && marker == markerApplication1 && !scanned {
			orientation = orientationIn(tiff, orientation)
		}
		if keepsJPEGSegment(marker, body) {
			kept = append(kept, data[at:end]...)
		}
		at = end
		if marker == markerStartOfScan {
			scanned = true
			next := nextMarker(data, at)
			kept = append(kept, data[at:next]...)
			at = next
		}
	}
	if !scanned {
		return nil, ErrUnreadable
	}
	return assembleJPEG(orientation, kept), nil
}

func keepsJPEGSegment(marker byte, body []byte) bool {
	switch {
	case marker == markerComment:
		return false
	case marker == markerApplication0 || marker == markerApplication14:
		return true
	case marker == markerApplication2:
		return bytes.HasPrefix(body, profileHeader)
	case marker > markerApplication0 && marker <= markerLastApplication:
		return false
	}
	return true
}

func nextMarker(data []byte, from int) int {
	for at := from; at+1 < len(data); at++ {
		if data[at] != markerPrefix {
			continue
		}
		following := data[at+1]
		stuffed := following == 0 || following == markerPrefix
		restart := following >= markerFirstRestart && following < markerStartOfImage
		if !stuffed && !restart {
			return at
		}
	}
	return len(data)
}

func assembleJPEG(orientation uint16, segments []byte) []byte {
	start := []byte{markerPrefix, markerStartOfImage}
	if orientation == uprightOrientation {
		return slices.Concat(start, segments)
	}
	payload := slices.Concat(exifHeader, orientationOnly(orientation))
	header := binary.BigEndian.AppendUint16([]byte{markerPrefix, markerApplication1}, uint16(len(payload)+2))
	return slices.Concat(start, header, payload, segments)
}

func orientationIn(tiff []byte, fallback uint16) uint16 {
	if len(tiff) < tiffHeaderBytes {
		return fallback
	}
	var order binary.ByteOrder
	switch string(tiff[:2]) {
	case "II":
		order = binary.LittleEndian
	case "MM":
		order = binary.BigEndian
	default:
		return fallback
	}
	directory := int(order.Uint32(tiff[4:]))
	if directory < tiffHeaderBytes || directory > len(tiff)-2 {
		return fallback
	}
	entries := tiff[directory+2:]
	count := int(order.Uint16(tiff[directory:]))
	for index := range count {
		if (index+1)*tiffEntryBytes > len(entries) {
			break
		}
		entry := entries[index*tiffEntryBytes:]
		if order.Uint16(entry) != orientationTag || order.Uint16(entry[2:]) != shortType {
			continue
		}
		if value := order.Uint16(entry[8:]); value >= uprightOrientation && value <= lastOrientation {
			return value
		}
	}
	return fallback
}

func orientationOnly(orientation uint16) []byte {
	order := binary.BigEndian
	tiff := order.AppendUint32([]byte("MM\x00\x2a"), tiffHeaderBytes)
	tiff = order.AppendUint16(tiff, 1)
	tiff = order.AppendUint16(tiff, orientationTag)
	tiff = order.AppendUint16(tiff, shortType)
	tiff = order.AppendUint32(tiff, 1)
	tiff = order.AppendUint16(tiff, orientation)
	tiff = order.AppendUint16(tiff, 0)
	return order.AppendUint32(tiff, 0)
}

func cleanPNG(data []byte) ([]byte, error) {
	cleaned := slices.Clone(pngSignature)
	pictured := false
	for at := len(pngSignature); at+pngChunkOverhead <= len(data); {
		length := int(binary.BigEndian.Uint32(data[at:]))
		if length < 0 || length > len(data)-at-pngChunkOverhead {
			return nil, ErrUnreadable
		}
		kind := string(data[at+4 : at+8])
		end := at + pngChunkOverhead + length
		if animationPNGChunks[kind] {
			return nil, ErrAnimated
		}
		if keptPNGChunks[kind] {
			cleaned = append(cleaned, data[at:end]...)
		}
		pictured = pictured || kind == "IDAT"
		if kind == "IEND" {
			if !pictured {
				return nil, ErrUnreadable
			}
			return cleaned, nil
		}
		at = end
	}
	return nil, ErrUnreadable
}

func cleanWebP(data []byte) ([]byte, error) {
	declared := int(binary.LittleEndian.Uint32(data[4:]))
	if declared < 4 || declared > len(data)-8 {
		return nil, ErrUnreadable
	}
	data = data[:declared+8]
	var chunks, turned []byte
	flagsAt := -1
	pictured := false
	for at := webpHeaderBytes; at+webpChunkHeader <= len(data); {
		kind := string(data[at : at+4])
		length := int(binary.LittleEndian.Uint32(data[at+4:]))
		if length < 0 || length > len(data)-at-webpChunkHeader {
			return nil, ErrUnreadable
		}
		body := data[at+webpChunkHeader : at+webpChunkHeader+length]
		end := min(at+webpChunkHeader+length+length%2, len(data))
		switch {
		case animationWebP[kind]:
			return nil, ErrAnimated
		case kind == "VP8X":
			if length < 1 || body[0]&webpAnimationBit != 0 {
				return nil, ErrAnimated
			}
			flagsAt = len(chunks) + webpChunkHeader
		case kind == "EXIF":
			tiff, _ := bytes.CutPrefix(body, exifHeader)
			if orientation := orientationIn(tiff, uprightOrientation); orientation != uprightOrientation {
				turned = webpChunk("EXIF", orientationOnly(orientation))
			}
		}
		if keptWebPChunks[kind] {
			chunks = append(chunks, data[at:end]...)
			if length%2 == 1 && end-at == webpChunkHeader+length {
				chunks = append(chunks, 0)
			}
		}
		pictured = pictured || kind == "VP8 " || kind == "VP8L"
		at = end
	}
	if !pictured {
		return nil, ErrUnreadable
	}
	if flagsAt >= 0 {
		chunks[flagsAt] &^= webpExifBit | webpXMPBit
		if turned != nil {
			chunks[flagsAt] |= webpExifBit
			chunks = append(chunks, turned...)
		}
	}
	cleaned := binary.LittleEndian.AppendUint32([]byte("RIFF"), uint32(len(chunks)+4))
	return slices.Concat(cleaned, []byte("WEBP"), chunks), nil
}

func webpChunk(kind string, body []byte) []byte {
	chunk := binary.LittleEndian.AppendUint32([]byte(kind), uint32(len(body)))
	chunk = append(chunk, body...)
	if len(body)%2 == 1 {
		chunk = append(chunk, 0)
	}
	return chunk
}
