package main

import (
	"encoding/json"
	"log/slog"
	"net/http"
)

type features struct {
	SmartSearch bool `json:"smart_search"`
}

func (deps routeDeps) features(w http.ResponseWriter, _ *http.Request) {
	w.Header().Set("Content-Type", "application/json")
	if err := json.NewEncoder(w).Encode(features{SmartSearch: deps.searchAssist != nil}); err != nil {
		slog.Error("write features response", "error", err)
	}
}
