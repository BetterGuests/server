package agentapi

import "testing"

func TestEveryToolHasATitleAndASafetyHint(t *testing.T) {
	for _, tool := range tools {
		name := tool["name"].(string)
		annotations := tool["annotations"].(schema)
		if title, _ := tool["title"].(string); title == "" || annotations["title"] != title {
			t.Errorf("%s has no matching title", name)
		}
		if _, ok := annotations["readOnlyHint"].(bool); !ok {
			t.Errorf("%s has no readOnlyHint", name)
		}
	}
}
