package identityproxy

import (
	"context"
	"fmt"
	"log/slog"
	"net/http"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
	"github.com/google/uuid"
)

const (
	probeDelay    = 10 * time.Second
	probeAttempts = 5
	probeSpacing  = 15 * time.Second
	probeTimeout  = 10 * time.Second
)

// Probe sends one signed status request to the identity service, as an
// unknown account (uuid.Nil, which matches no sessions). A 200 proves the
// private network path, the shared secret and the service's database all
// work, without touching anyone's data.
func (client *Client) Probe(ctx context.Context) error {
	ctx, cancel := context.WithTimeout(ctx, probeTimeout)
	defer cancel()
	target := *client.config.BaseURL
	target.Path = "/internal/v1/status"
	request, err := http.NewRequestWithContext(ctx, http.MethodGet, target.String(), nil)
	if err != nil {
		return err
	}
	if err := identity.Sign(request, client.config.Secret, uuid.Nil, nil, client.now()); err != nil {
		return err
	}
	response, err := client.http.Do(request)
	if err != nil {
		return fmt.Errorf("unreachable: %T", err)
	}
	defer response.Body.Close()
	if response.StatusCode != http.StatusOK {
		return fmt.Errorf("answered %d (401 means the shared secrets differ)", response.StatusCode)
	}
	return nil
}

// LogReachability probes the service in the background after start-up and
// logs the result, so every deploy shows whether the connection works. It
// never blocks or stops the API.
func (client *Client) LogReachability(ctx context.Context) {
	timer := time.NewTimer(probeDelay)
	defer timer.Stop()
	var err error
	for attempt := 1; attempt <= probeAttempts; attempt++ {
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
		}
		if err = client.Probe(ctx); err == nil {
			slog.Info("Identity service reachable", "url", client.config.BaseURL.String())
			return
		}
		timer.Reset(probeSpacing)
	}
	slog.Error("Identity service probe failed", "url", client.config.BaseURL.String(), "error", err.Error())
}
