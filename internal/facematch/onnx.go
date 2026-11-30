package facematch

import (
	"encoding/binary"
	"errors"
	"fmt"
	"math"

	"google.golang.org/protobuf/encoding/protowire"
)

const (
	modelGraphField = 7

	graphNodeField        = 1
	graphInitializerField = 5
	graphOutputField      = 12

	nodeInputField     = 1
	nodeOutputField    = 2
	nodeOperatorField  = 4
	nodeAttributeField = 5

	attributeNameField     = 1
	attributeNumberField   = 2
	attributeIntegerField  = 3
	attributeTextField     = 4
	attributeIntegersField = 8

	tensorDimensionField = 1
	tensorTypeField      = 2
	tensorFloatsField    = 4
	tensorNameField      = 8
	tensorRawField       = 9

	valueNameField = 1

	floatType    = 1
	integerType  = 7
	maxDimension = 1 << 24
)

var errModelFormat = errors.New("unsupported face model file")

type wireField struct {
	number  protowire.Number
	scalar  uint64
	payload []byte
}

func eachField(message []byte, visit func(wireField) error) error {
	for len(message) > 0 {
		number, kind, length := protowire.ConsumeTag(message)
		if length < 0 {
			return errModelFormat
		}
		message = message[length:]
		field := wireField{number: number}
		switch kind {
		case protowire.VarintType:
			field.scalar, length = protowire.ConsumeVarint(message)
		case protowire.Fixed32Type:
			var value uint32
			value, length = protowire.ConsumeFixed32(message)
			field.scalar = uint64(value)
		case protowire.Fixed64Type:
			field.scalar, length = protowire.ConsumeFixed64(message)
		case protowire.BytesType:
			field.payload, length = protowire.ConsumeBytes(message)
		default:
			return errModelFormat
		}
		if length < 0 {
			return errModelFormat
		}
		message = message[length:]
		if err := visit(field); err != nil {
			return err
		}
	}
	return nil
}

func integersIn(field wireField) ([]int64, error) {
	if field.payload == nil {
		return []int64{int64(field.scalar)}, nil
	}
	var values []int64
	for rest := field.payload; len(rest) > 0; {
		value, length := protowire.ConsumeVarint(rest)
		if length < 0 {
			return nil, errModelFormat
		}
		values = append(values, int64(value))
		rest = rest[length:]
	}
	return values, nil
}

func parseModel(model []byte) (*graph, error) {
	parsed := &graph{weights: map[string]*tensor{}, integers: map[string][]int{}}
	err := eachField(model, func(field wireField) error {
		if field.number != modelGraphField {
			return nil
		}
		return eachField(field.payload, parsed.addField)
	})
	if err != nil {
		return nil, err
	}
	if len(parsed.nodes) == 0 || len(parsed.outputs) == 0 {
		return nil, errModelFormat
	}
	return parsed, nil
}

func (parsed *graph) addField(field wireField) error {
	switch field.number {
	case graphNodeField:
		step, err := parseNode(field.payload)
		parsed.nodes = append(parsed.nodes, step)
		return err
	case graphInitializerField:
		return parsed.addInitializer(field.payload)
	case graphOutputField:
		return eachField(field.payload, func(value wireField) error {
			if value.number == valueNameField {
				parsed.outputs = append(parsed.outputs, string(value.payload))
			}
			return nil
		})
	}
	return nil
}

func parseNode(message []byte) (node, error) {
	step := node{attributes: map[string]attribute{}}
	err := eachField(message, func(field wireField) error {
		switch field.number {
		case nodeInputField:
			step.inputs = append(step.inputs, string(field.payload))
		case nodeOutputField:
			step.outputs = append(step.outputs, string(field.payload))
		case nodeOperatorField:
			step.operator = string(field.payload)
		case nodeAttributeField:
			name, value, err := parseAttribute(field.payload)
			step.attributes[name] = value
			return err
		}
		return nil
	})
	return step, err
}

func parseAttribute(message []byte) (string, attribute, error) {
	var name string
	var value attribute
	err := eachField(message, func(field wireField) error {
		switch field.number {
		case attributeNameField:
			name = string(field.payload)
		case attributeNumberField:
			value.number = math.Float32frombits(uint32(field.scalar))
		case attributeIntegerField:
			value.integer = int64(field.scalar)
		case attributeTextField:
			value.text = string(field.payload)
		case attributeIntegersField:
			values, err := integersIn(field)
			value.list = append(value.list, values...)
			return err
		}
		return nil
	})
	return name, value, err
}

func littleEndianBytes(field wireField) []byte {
	if field.payload != nil {
		return field.payload
	}
	return binary.LittleEndian.AppendUint32(nil, uint32(field.scalar))
}

func (parsed *graph) addInitializer(message []byte) error {
	var name string
	var kind uint64
	var shape []int
	var raw []byte
	err := eachField(message, func(field wireField) error {
		switch field.number {
		case tensorDimensionField:
			values, err := integersIn(field)
			for _, value := range values {
				if value < 0 || value > maxDimension {
					return errModelFormat
				}
				shape = append(shape, int(value))
			}
			return err
		case tensorTypeField:
			kind = field.scalar
		case tensorNameField:
			name = string(field.payload)
		case tensorRawField, tensorFloatsField:
			raw = append(raw, littleEndianBytes(field)...)
		}
		return nil
	})
	if err != nil {
		return err
	}
	count := sizeOf(shape)
	switch {
	case kind == floatType && len(raw) == count*4:
		values := make([]float32, count)
		for i := range values {
			values[i] = math.Float32frombits(binary.LittleEndian.Uint32(raw[i*4:]))
		}
		parsed.weights[name] = &tensor{shape: shape, data: values}
	case kind == integerType && len(raw) == count*8:
		values := make([]int, count)
		for i := range values {
			values[i] = int(int64(binary.LittleEndian.Uint64(raw[i*8:])))
		}
		parsed.integers[name] = values
	default:
		return fmt.Errorf("%w: weight %q", errModelFormat, name)
	}
	return nil
}
