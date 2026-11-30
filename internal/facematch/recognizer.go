package facematch

import (
	"context"
	"fmt"
	"math"
)

const (
	recognizerInput  = "data"
	recognizerOutput = "fc1"
	alignedSide      = 112
	templateLength   = 128
)

var alignedLandmarks = [landmarkCount]point{
	{38.2946, 51.6963}, {73.5318, 51.5014}, {56.0252, 71.7366}, {41.5493, 92.3655}, {70.7299, 92.2041},
}

func centerOf(points [landmarkCount]point) point {
	var center point
	for _, each := range points {
		center.x += each.x / landmarkCount
		center.y += each.y / landmarkCount
	}
	return center
}

func alignedFace(source picture, landmarks [landmarkCount]point) (picture, error) {
	from, to := centerOf(landmarks), centerOf(alignedLandmarks)
	var along, across, spread float64
	for i, mark := range landmarks {
		x, y := mark.x-from.x, mark.y-from.y
		targetX, targetY := alignedLandmarks[i].x-to.x, alignedLandmarks[i].y-to.y
		along += x*targetX + y*targetY
		across += x*targetY - y*targetX
		spread += x*x + y*y
	}
	if spread == 0 {
		return picture{}, errPicture
	}
	cosine, sine := along/spread, across/spread
	determinant := cosine*cosine + sine*sine
	if determinant == 0 || math.IsNaN(determinant) || math.IsInf(determinant, 0) {
		return picture{}, errPicture
	}
	aligned := newPicture(alignedSide, alignedSide)
	for y := range alignedSide {
		for x := range alignedSide {
			offsetX, offsetY := float64(x)-to.x, float64(y)-to.y
			sourceX := (cosine*offsetX+sine*offsetY)/determinant + from.x
			sourceY := (cosine*offsetY-sine*offsetX)/determinant + from.y
			for channel := range channelCount {
				aligned.pixels[(y*alignedSide+x)*channelCount+channel] = toByte(source.sample(sourceX, sourceY, channel))
			}
		}
	}
	return aligned, nil
}

func faceTemplate(ctx context.Context, model *graph, aligned picture) ([]float32, error) {
	input := newTensor(1, channelCount, aligned.height, aligned.width)
	for position := range aligned.width * aligned.height {
		for channel := range channelCount {
			input.data[channel*aligned.width*aligned.height+position] = float32(aligned.pixels[position*channelCount+channel])
		}
	}
	outputs, err := model.run(ctx, recognizerInput, input)
	clear(input.data)
	if err != nil {
		return nil, err
	}
	output, ok := outputs[recognizerOutput]
	if !ok || len(output.data) != templateLength {
		return nil, fmt.Errorf("%w: recognizer output", errModelFormat)
	}
	return output.data, nil
}

func cosineSimilarity(first, second []float32) (float64, error) {
	var product, firstNorm, secondNorm float64
	for i := range first {
		a, b := float64(first[i]), float64(second[i])
		product += a * b
		firstNorm += a * a
		secondNorm += b * b
	}
	similarity := product / math.Sqrt(firstNorm*secondNorm)
	if math.IsNaN(similarity) || math.IsInf(similarity, 0) {
		return 0, errPicture
	}
	return min(max(similarity, -1), 1), nil
}
