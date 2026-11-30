package facematch

import (
	"bytes"
	"errors"
	"image"
	"image/draw"
	_ "image/jpeg"
	_ "image/png"
	"math"
)

const (
	channelCount  = 3
	maxPixelCount = 40_000_000
)

var errPicture = errors.New("the photo can't be compared")

func decodePicture(encoded []byte) (picture, error) {
	config, _, err := image.DecodeConfig(bytes.NewReader(encoded))
	if err != nil || config.Width < 1 || config.Height < 1 || config.Width > maxPixelCount/config.Height {
		return picture{}, errPicture
	}
	decoded, _, err := image.Decode(bytes.NewReader(encoded))
	if err != nil {
		return picture{}, errPicture
	}
	bounds := decoded.Bounds()
	canvas := image.NewRGBA(image.Rect(0, 0, bounds.Dx(), bounds.Dy()))
	draw.Draw(canvas, canvas.Bounds(), decoded, bounds.Min, draw.Src)
	converted := newPicture(bounds.Dx(), bounds.Dy())
	for i := range bounds.Dx() * bounds.Dy() {
		copy(converted.pixels[i*channelCount:(i+1)*channelCount], canvas.Pix[i*4:])
	}
	clear(canvas.Pix)
	return converted, nil
}

func newPicture(width, height int) picture {
	return picture{width: width, height: height, pixels: make([]uint8, width*height*channelCount)}
}

func (source picture) sample(x, y float64, channel int) float64 {
	left, top := int(math.Floor(x)), int(math.Floor(y))
	alongX, alongY := x-float64(left), y-float64(top)
	at := func(column, row int) float64 {
		if column < 0 || row < 0 || column >= source.width || row >= source.height {
			return 0
		}
		return float64(source.pixels[(row*source.width+column)*channelCount+channel])
	}
	upper := at(left, top)*(1-alongX) + at(left+1, top)*alongX
	lower := at(left, top+1)*(1-alongX) + at(left+1, top+1)*alongX
	return upper*(1-alongY) + lower*alongY
}

func toByte(value float64) uint8 {
	return uint8(min(max(math.Round(value), 0), 255))
}

func (source picture) shrunkTo(longestSide int) picture {
	longest := max(source.width, source.height)
	if longest <= longestSide {
		return source
	}
	scale := float64(longestSide) / float64(longest)
	width := max(1, int(math.Round(float64(source.width)*scale)))
	height := max(1, int(math.Round(float64(source.height)*scale)))
	result := newPicture(width, height)
	clamp := func(value float64, size int) float64 { return min(max(value, 0), float64(size-1)) }
	for y := range height {
		sourceY := clamp((float64(y)+0.5)/scale-0.5, source.height)
		for x := range width {
			sourceX := clamp((float64(x)+0.5)/scale-0.5, source.width)
			for channel := range channelCount {
				result.pixels[(y*width+x)*channelCount+channel] = toByte(source.sample(sourceX, sourceY, channel))
			}
		}
	}
	return result
}

func (source picture) turnedClockwise() picture {
	result := newPicture(source.height, source.width)
	for y := range result.height {
		for x := range result.width {
			from := ((source.height-1-x)*source.width + y) * channelCount
			copy(result.pixels[(y*result.width+x)*channelCount:][:channelCount], source.pixels[from:])
		}
	}
	return result
}
