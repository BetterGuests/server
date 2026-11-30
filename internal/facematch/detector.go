package facematch

import (
	"cmp"
	"context"
	"fmt"
	"math"
	"slices"
	"strconv"
)

const (
	landmarkCount      = 5
	detectorInput      = "input"
	detectorDivisor    = 32
	detectionThreshold = 0.8
	overlapThreshold   = 0.3
	longestSide        = 1280
)

var detectorStrides = []int{8, 16, 32}

func paddedSize(size int) int {
	return (size + detectorDivisor - 1) / detectorDivisor * detectorDivisor
}

func detectorTensor(source picture) *tensor {
	width, height := paddedSize(source.width), paddedSize(source.height)
	input := newTensor(1, channelCount, height, width)
	for y := range source.height {
		for x := range source.width {
			pixel := source.pixels[(y*source.width+x)*channelCount:]
			for channel := range channelCount {
				input.data[(channel*height+y)*width+x] = float32(pixel[channelCount-1-channel])
			}
		}
	}
	return input
}

func detectFaces(ctx context.Context, model *graph, source picture) ([]detection, error) {
	input := detectorTensor(source)
	height, width := input.shape[2], input.shape[3]
	outputs, err := model.run(ctx, detectorInput, input)
	clear(input.data)
	if err != nil {
		return nil, err
	}
	var found []detection
	for _, stride := range detectorStrides {
		candidates, err := decodeStride(outputs, stride, height/stride, width/stride)
		if err != nil {
			return nil, err
		}
		found = append(found, candidates...)
	}
	return suppressOverlaps(found), nil
}

func decodeStride(outputs map[string]*tensor, stride, rows, columns int) ([]detection, error) {
	suffix := strconv.Itoa(stride)
	widths := map[string]int{"cls_": 1, "obj_": 1, "bbox_": 4, "kps_": landmarkCount * 2}
	for prefix, perCell := range widths {
		output, ok := outputs[prefix+suffix]
		if !ok || len(output.data) != rows*columns*perCell {
			return nil, fmt.Errorf("%w: detector output %s%s", errModelFormat, prefix, suffix)
		}
	}
	classes, objects := outputs["cls_"+suffix].data, outputs["obj_"+suffix].data
	boxes, marks := outputs["bbox_"+suffix].data, outputs["kps_"+suffix].data
	unit := func(value float32) float64 { return min(max(float64(value), 0), 1) }
	var found []detection
	for row := range rows {
		for column := range columns {
			cell := row*columns + column
			score := math.Sqrt(unit(classes[cell]) * unit(objects[cell]))
			if score < detectionThreshold {
				continue
			}
			box := boxes[cell*4:]
			centerX := (float64(column) + float64(box[0])) * float64(stride)
			centerY := (float64(row) + float64(box[1])) * float64(stride)
			width := math.Exp(float64(box[2])) * float64(stride)
			height := math.Exp(float64(box[3])) * float64(stride)
			face := detection{left: centerX - width/2, top: centerY - height/2, width: width, height: height, score: score}
			for i := range face.landmarks {
				face.landmarks[i] = point{
					x: (float64(marks[cell*landmarkCount*2+i*2]) + float64(column)) * float64(stride),
					y: (float64(marks[cell*landmarkCount*2+i*2+1]) + float64(row)) * float64(stride),
				}
			}
			found = append(found, face)
		}
	}
	return found, nil
}

func overlap(first, second detection) float64 {
	width := min(first.left+first.width, second.left+second.width) - max(first.left, second.left)
	height := min(first.top+first.height, second.top+second.height) - max(first.top, second.top)
	if width <= 0 || height <= 0 {
		return 0
	}
	shared := width * height
	return shared / (first.width*first.height + second.width*second.height - shared)
}

func suppressOverlaps(candidates []detection) []detection {
	slices.SortStableFunc(candidates, func(a, b detection) int { return cmp.Compare(b.score, a.score) })
	var kept []detection
	for _, candidate := range candidates {
		if !slices.ContainsFunc(kept, func(other detection) bool { return overlap(candidate, other) > overlapThreshold }) {
			kept = append(kept, candidate)
		}
	}
	return kept
}

func largestFace(faces []detection) detection {
	return slices.MaxFunc(faces, func(a, b detection) int { return cmp.Compare(a.width*a.height, b.width*b.height) })
}
