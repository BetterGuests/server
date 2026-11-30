package main

import (
	"context"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/facematch"
	"github.com/BetterGuests/BetterGuests-Server/internal/logging"
)

const (
	defaultDirectory = "internal/facematch/models"
	downloadDeadline = 5 * time.Minute
	maxModelBytes    = 64 << 20
)

func main() {
	logging.Configure()
	directory := flag.String("dir", defaultDirectory, "where to put the verified models")
	from := flag.String("from", "", "copy from this folder instead of downloading")
	flag.Parse()
	ctx, cancel := context.WithTimeout(context.Background(), downloadDeadline)
	defer cancel()
	for _, model := range []facematch.Model{facematch.Detector, facematch.Recognizer} {
		read := func() ([]byte, error) { return download(ctx, model.Source) }
		if *from != "" {
			read = func() ([]byte, error) { return os.ReadFile(filepath.Join(*from, model.File)) }
		}
		if err := install(*directory, model, read); err != nil {
			slog.Error("Face model setup failed", "model", model.File, "error", err)
			os.Exit(1)
		}
		slog.Info("Face model verified", "model", model.File)
	}
}

func install(directory string, model facematch.Model, read func() ([]byte, error)) error {
	path := filepath.Join(directory, model.File)
	if present, err := os.ReadFile(path); err == nil && model.Verify(present) == nil {
		return nil
	}
	content, err := read()
	if err != nil {
		return err
	}
	if err := model.Verify(content); err != nil {
		return err
	}
	if err := os.MkdirAll(directory, 0o755); err != nil {
		return err
	}
	return os.WriteFile(path, content, 0o644)
}

func download(ctx context.Context, source string) ([]byte, error) {
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, source, nil)
	if err != nil {
		return nil, err
	}
	response, err := http.DefaultClient.Do(request)
	if err != nil {
		return nil, err
	}
	defer func() { _ = response.Body.Close() }()
	if response.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("download answered %s", response.Status)
	}
	return io.ReadAll(io.LimitReader(response.Body, maxModelBytes))
}
