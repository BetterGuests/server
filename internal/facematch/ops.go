package facematch

import (
	"errors"
	"fmt"
	"math"
	"runtime"
	"slices"
	"sync"
)

var errShape = errors.New("unexpected tensor shape")

func sizeOf(shape []int) int {
	size := 1
	for _, dimension := range shape {
		size *= dimension
	}
	return size
}

func newTensor(shape ...int) *tensor {
	return &tensor{shape: shape, data: make([]float32, sizeOf(shape))}
}

type operator func(step node, arguments []*tensor) (*tensor, error)

var operators = map[string]struct {
	arguments int
	run       operator
}{
	"Add":                {2, add},
	"BatchNormalization": {5, batchNormalization},
	"Conv":               {2, convolution},
	"Dropout":            {1, passThrough},
	"Flatten":            {1, flatten},
	"Gemm":               {2, matrixProduct},
	"MaxPool":            {1, maxPool},
	"Mul":                {2, multiply},
	"PRelu":              {2, parametricRelu},
	"Relu":               {1, relu},
	"Reshape":            {2, reshape},
	"Resize":             {3, resizeNearest},
	"Sigmoid":            {1, sigmoid},
	"Sub":                {2, subtract},
	"Transpose":          {1, transpose},
}

func apply(step node, arguments []*tensor) (*tensor, error) {
	known, ok := operators[step.operator]
	if !ok || len(arguments) < known.arguments {
		return nil, fmt.Errorf("%w: operator or argument count", errModelFormat)
	}
	return known.run(step, arguments)
}

func parallelFor(count int, work func(int)) {
	workers := min(runtime.GOMAXPROCS(0), count)
	if workers <= 1 {
		for i := range count {
			work(i)
		}
		return
	}
	var group sync.WaitGroup
	var once sync.Once
	var failure any
	for worker := range workers {
		group.Add(1)
		go func() {
			defer group.Done()
			defer func() {
				if recovered := recover(); recovered != nil {
					once.Do(func() { failure = recovered })
				}
			}()
			for i := worker; i < count; i += workers {
				work(i)
			}
		}()
	}
	group.Wait()
	if failure != nil {
		panic(failure)
	}
}

func addScaled(target, source []float32, weight float32) {
	source = source[:len(target)]
	for len(target) >= 8 {
		t, s := (*[8]float32)(target), (*[8]float32)(source)
		t[0] += weight * s[0]
		t[1] += weight * s[1]
		t[2] += weight * s[2]
		t[3] += weight * s[3]
		t[4] += weight * s[4]
		t[5] += weight * s[5]
		t[6] += weight * s[6]
		t[7] += weight * s[7]
		target, source = target[8:], source[8:]
	}
	for i := range target {
		target[i] += weight * source[i]
	}
}

type window struct {
	kernelHeight, kernelWidth int
	strideY, strideX          int
	padTop, padLeft           int
	padBottom, padRight       int
}

func windowOf(step node, kernelHeight, kernelWidth int) (window, error) {
	view := window{kernelHeight: kernelHeight, kernelWidth: kernelWidth, strideY: 1, strideX: 1}
	if strides := step.attributes["strides"].list; len(strides) == 2 {
		view.strideY, view.strideX = int(strides[0]), int(strides[1])
	}
	if pads := step.attributes["pads"].list; len(pads) == 4 {
		view.padTop, view.padLeft, view.padBottom, view.padRight = int(pads[0]), int(pads[1]), int(pads[2]), int(pads[3])
	}
	for _, dilation := range step.attributes["dilations"].list {
		if dilation != 1 {
			return window{}, fmt.Errorf("%w: dilation", errModelFormat)
		}
	}
	if view.strideY < 1 || view.strideX < 1 || kernelHeight < 1 || kernelWidth < 1 {
		return window{}, errShape
	}
	return view, nil
}

func (view window) outputSize(height, width int) (int, int, error) {
	outHeight := (height+view.padTop+view.padBottom-view.kernelHeight)/view.strideY + 1
	outWidth := (width+view.padLeft+view.padRight-view.kernelWidth)/view.strideX + 1
	if outHeight < 1 || outWidth < 1 {
		return 0, 0, errShape
	}
	return outHeight, outWidth, nil
}

func positionsInside(inputLength, outputLength, stride, offset int) (int, int) {
	first := 0
	if offset < 0 {
		first = (-offset + stride - 1) / stride
	}
	last := -1
	if inputLength-1-offset >= 0 {
		last = (inputLength - 1 - offset) / stride
	}
	return first, min(last, outputLength-1)
}

func convolution(step node, arguments []*tensor) (*tensor, error) {
	input, weights := arguments[0], arguments[1]
	if len(input.shape) != 4 || len(weights.shape) != 4 || input.shape[0] != 1 {
		return nil, errShape
	}
	channels, height, width := input.shape[1], input.shape[2], input.shape[3]
	outChannels, groupChannels := weights.shape[0], weights.shape[1]
	groups := max(1, int(step.attributes["group"].integer))
	if groupChannels*groups != channels || outChannels%groups != 0 {
		return nil, errShape
	}
	view, err := windowOf(step, weights.shape[2], weights.shape[3])
	if err != nil {
		return nil, err
	}
	outHeight, outWidth, err := view.outputSize(height, width)
	if err != nil {
		return nil, err
	}
	var bias []float32
	if len(arguments) > 2 {
		bias = arguments[2].data
		if len(bias) != outChannels {
			return nil, errShape
		}
	}
	output := newTensor(1, outChannels, outHeight, outWidth)
	pointwise := view == window{kernelHeight: 1, kernelWidth: 1, strideY: 1, strideX: 1}
	outPerGroup := outChannels / groups
	parallelFor(outChannels, func(channel int) {
		target := output.data[channel*outHeight*outWidth : (channel+1)*outHeight*outWidth]
		if bias != nil {
			for i := range target {
				target[i] = bias[channel]
			}
		}
		firstInput := channel / outPerGroup * groupChannels
		kernel := weights.data[channel*groupChannels*view.kernelHeight*view.kernelWidth:]
		for local := range groupChannels {
			plane := input.data[(firstInput+local)*height*width : (firstInput+local+1)*height*width]
			if pointwise {
				addScaled(target, plane, kernel[local])
				continue
			}
			for ky := range view.kernelHeight {
				for kx := range view.kernelWidth {
					weight := kernel[(local*view.kernelHeight+ky)*view.kernelWidth+kx]
					view.accumulate(target, plane, weight, ky, kx, height, width, outHeight, outWidth)
				}
			}
		}
	})
	return output, nil
}

func (view window) accumulate(target, plane []float32, weight float32, ky, kx, height, width, outHeight, outWidth int) {
	offsetY, offsetX := ky-view.padTop, kx-view.padLeft
	firstY, lastY := positionsInside(height, outHeight, view.strideY, offsetY)
	firstX, lastX := positionsInside(width, outWidth, view.strideX, offsetX)
	if firstX > lastX {
		return
	}
	for y := firstY; y <= lastY; y++ {
		sourceRow := (y*view.strideY + offsetY) * width
		row := target[y*outWidth+firstX : y*outWidth+lastX+1]
		start := sourceRow + firstX*view.strideX + offsetX
		if view.strideX == 1 {
			addScaled(row, plane[start:start+len(row)], weight)
			continue
		}
		for x := range row {
			row[x] += weight * plane[start+x*view.strideX]
		}
	}
}

func maxPool(step node, arguments []*tensor) (*tensor, error) {
	input := arguments[0]
	kernel := step.attributes["kernel_shape"].list
	if len(input.shape) != 4 || input.shape[0] != 1 || len(kernel) != 2 || step.attributes["ceil_mode"].integer != 0 {
		return nil, errShape
	}
	view, err := windowOf(step, int(kernel[0]), int(kernel[1]))
	if err != nil {
		return nil, err
	}
	channels, height, width := input.shape[1], input.shape[2], input.shape[3]
	outHeight, outWidth, err := view.outputSize(height, width)
	if err != nil {
		return nil, err
	}
	output := newTensor(1, channels, outHeight, outWidth)
	parallelFor(channels, func(channel int) {
		plane := input.data[channel*height*width:]
		for y := range outHeight {
			for x := range outWidth {
				best := float32(math.Inf(-1))
				for ky := range view.kernelHeight {
					for kx := range view.kernelWidth {
						sy, sx := y*view.strideY+ky-view.padTop, x*view.strideX+kx-view.padLeft
						if sy >= 0 && sy < height && sx >= 0 && sx < width {
							best = max(best, plane[sy*width+sx])
						}
					}
				}
				output.data[(channel*outHeight+y)*outWidth+x] = best
			}
		}
	})
	return output, nil
}

func perChannel(input *tensor) (int, int, error) {
	if len(input.shape) < 2 || input.shape[0] != 1 || input.shape[1] < 1 {
		return 0, 0, errShape
	}
	return input.shape[1], len(input.data) / input.shape[1], nil
}

func batchNormalization(step node, arguments []*tensor) (*tensor, error) {
	input, scale, shift, mean, variance := arguments[0], arguments[1], arguments[2], arguments[3], arguments[4]
	channels, span, err := perChannel(input)
	if err != nil {
		return nil, err
	}
	for _, parameter := range []*tensor{scale, shift, mean, variance} {
		if len(parameter.data) != channels {
			return nil, errShape
		}
	}
	epsilon := float64(step.attributes["epsilon"].number)
	output := newTensor(slices.Clone(input.shape)...)
	for channel := range channels {
		factor := float32(float64(scale.data[channel]) / math.Sqrt(float64(variance.data[channel])+epsilon))
		offset := shift.data[channel] - mean.data[channel]*factor
		for i := channel * span; i < (channel+1)*span; i++ {
			output.data[i] = input.data[i]*factor + offset
		}
	}
	return output, nil
}

func parametricRelu(_ node, arguments []*tensor) (*tensor, error) {
	input, slopes := arguments[0], arguments[1]
	channels, span, err := perChannel(input)
	if err != nil || len(slopes.data) != channels {
		return nil, errShape
	}
	output := newTensor(slices.Clone(input.shape)...)
	for channel := range channels {
		for i := channel * span; i < (channel+1)*span; i++ {
			value := input.data[i]
			if value < 0 {
				value *= slopes.data[channel]
			}
			output.data[i] = value
		}
	}
	return output, nil
}

func elementwise(input *tensor, change func(index int, value float32) float32) *tensor {
	output := newTensor(slices.Clone(input.shape)...)
	for i, value := range input.data {
		output.data[i] = change(i, value)
	}
	return output
}

func combine(arguments []*tensor, merge func(a, b float32) float32) (*tensor, error) {
	left, right := arguments[0], arguments[1]
	if len(right.data) != 1 && !slices.Equal(left.shape, right.shape) {
		return nil, errShape
	}
	scalar := len(right.data) == 1
	return elementwise(left, func(i int, value float32) float32 {
		if scalar {
			return merge(value, right.data[0])
		}
		return merge(value, right.data[i])
	}), nil
}

func add(_ node, arguments []*tensor) (*tensor, error) {
	return combine(arguments, func(a, b float32) float32 { return a + b })
}

func subtract(_ node, arguments []*tensor) (*tensor, error) {
	return combine(arguments, func(a, b float32) float32 { return a - b })
}

func multiply(_ node, arguments []*tensor) (*tensor, error) {
	return combine(arguments, func(a, b float32) float32 { return a * b })
}

func relu(_ node, arguments []*tensor) (*tensor, error) {
	return elementwise(arguments[0], func(_ int, value float32) float32 { return max(value, 0) }), nil
}

func sigmoid(_ node, arguments []*tensor) (*tensor, error) {
	return elementwise(arguments[0], func(_ int, value float32) float32 {
		return float32(1 / (1 + math.Exp(-float64(value))))
	}), nil
}

func passThrough(_ node, arguments []*tensor) (*tensor, error) {
	return arguments[0], nil
}

func flatten(_ node, arguments []*tensor) (*tensor, error) {
	input := arguments[0]
	if len(input.shape) < 2 {
		return nil, errShape
	}
	return &tensor{shape: []int{input.shape[0], sizeOf(input.shape[1:])}, data: input.data}, nil
}

func reshape(_ node, arguments []*tensor) (*tensor, error) {
	input, wanted := arguments[0], arguments[1].shape
	if len(wanted) != 3 || wanted[0] < 1 || wanted[2] < 1 || len(input.data)%(wanted[0]*wanted[2]) != 0 {
		return nil, errShape
	}
	shape := []int{wanted[0], len(input.data) / (wanted[0] * wanted[2]), wanted[2]}
	return &tensor{shape: shape, data: input.data}, nil
}

func matrixProduct(step node, arguments []*tensor) (*tensor, error) {
	left, right := arguments[0], arguments[1]
	for name, required := range map[string]float32{"alpha": 1, "beta": 1} {
		if value, set := step.attributes[name]; set && value.number != required {
			return nil, fmt.Errorf("%w: scaled matrix product", errModelFormat)
		}
	}
	if step.attributes["transA"].integer != 0 || step.attributes["transB"].integer != 1 {
		return nil, fmt.Errorf("%w: matrix layout", errModelFormat)
	}
	if len(left.shape) != 2 || len(right.shape) != 2 || left.shape[0] != 1 || left.shape[1] != right.shape[1] {
		return nil, errShape
	}
	columns, inner := right.shape[0], right.shape[1]
	output := newTensor(1, columns)
	parallelFor(columns, func(column int) {
		var sum float32
		for i, value := range right.data[column*inner : (column+1)*inner] {
			sum += value * left.data[i]
		}
		output.data[column] = sum
	})
	if len(arguments) > 2 {
		if len(arguments[2].data) != columns {
			return nil, errShape
		}
		for i, value := range arguments[2].data {
			output.data[i] += value
		}
	}
	return output, nil
}

func resizeNearest(step node, arguments []*tensor) (*tensor, error) {
	input, scales := arguments[0], arguments[2].data
	if step.attributes["mode"].text != "nearest" || step.attributes["coordinate_transformation_mode"].text != "asymmetric" ||
		step.attributes["nearest_mode"].text != "floor" {
		return nil, fmt.Errorf("%w: resize mode", errModelFormat)
	}
	if len(input.shape) != 4 || len(scales) != 4 || scales[0] != 1 || scales[1] != 1 || scales[2] < 1 || scales[3] < 1 {
		return nil, errShape
	}
	channels, height, width := input.shape[1], input.shape[2], input.shape[3]
	outHeight, outWidth := int(float32(height)*scales[2]), int(float32(width)*scales[3])
	output := newTensor(1, channels, outHeight, outWidth)
	for channel := range channels {
		for y := range outHeight {
			sourceY := min(int(float32(y)/scales[2]), height-1)
			for x := range outWidth {
				sourceX := min(int(float32(x)/scales[3]), width-1)
				output.data[(channel*outHeight+y)*outWidth+x] = input.data[(channel*height+sourceY)*width+sourceX]
			}
		}
	}
	return output, nil
}

func transpose(step node, arguments []*tensor) (*tensor, error) {
	input := arguments[0]
	if !slices.Equal(step.attributes["perm"].list, []int64{0, 2, 3, 1}) || len(input.shape) != 4 || input.shape[0] != 1 {
		return nil, errShape
	}
	channels, height, width := input.shape[1], input.shape[2], input.shape[3]
	output := newTensor(1, height, width, channels)
	for channel := range channels {
		for position := range height * width {
			output.data[position*channels+channel] = input.data[channel*height*width+position]
		}
	}
	return output, nil
}
