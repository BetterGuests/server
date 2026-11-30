package facematch

import (
	"context"
	"fmt"
)

func (model *graph) run(ctx context.Context, inputName string, input *tensor) (map[string]*tensor, error) {
	remainingUses := map[string]int{}
	for _, step := range model.nodes {
		for _, name := range step.inputs {
			remainingUses[name]++
		}
	}
	for _, name := range model.outputs {
		remainingUses[name]++
	}
	values := map[string]*tensor{inputName: input}
	for _, step := range model.nodes {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		arguments, err := model.argumentsFor(step, values)
		if err != nil {
			return nil, err
		}
		result, err := apply(step, arguments)
		if err != nil {
			return nil, fmt.Errorf("%s: %w", step.operator, err)
		}
		if len(step.outputs) == 0 {
			return nil, errModelFormat
		}
		values[step.outputs[0]] = result
		for _, name := range step.inputs {
			remainingUses[name]--
			if remainingUses[name] == 0 {
				delete(values, name)
			}
		}
	}
	results := map[string]*tensor{}
	for _, name := range model.outputs {
		value, ok := values[name]
		if !ok {
			return nil, fmt.Errorf("%w: missing output %q", errModelFormat, name)
		}
		results[name] = value
	}
	return results, nil
}

func (model *graph) argumentsFor(step node, values map[string]*tensor) ([]*tensor, error) {
	arguments := make([]*tensor, 0, len(step.inputs))
	for _, name := range step.inputs {
		if value, ok := values[name]; ok {
			arguments = append(arguments, value)
			continue
		}
		if value, ok := model.weights[name]; ok {
			arguments = append(arguments, value)
			continue
		}
		if integers, ok := model.integers[name]; ok {
			arguments = append(arguments, &tensor{shape: integers})
			continue
		}
		return nil, fmt.Errorf("%w: missing input %q", errModelFormat, name)
	}
	return arguments, nil
}
