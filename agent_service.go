package main

import (
	"crypto/subtle"
	"errors"
	"log/slog"
	"net/http"
	"net/http/httputil"
	"net/url"
	"strings"
)

const (
	agentServiceSecretHeader  = "X-Agent-Service-Secret"
	agentServiceSecretMinimum = 32
)

type agentService struct {
	proxy  http.Handler
	secret string
}

func buildAgentService(lookup func(string) string) (agentService, error) {
	address := strings.TrimSpace(lookup("AGENT_SERVICE_URL"))
	if address == "" {
		return agentService{}, nil
	}
	target, err := url.Parse(address)
	if err != nil || target.Host == "" || (target.Scheme != "http" && target.Scheme != "https") {
		return agentService{}, errors.New("AGENT_SERVICE_URL must be an http or https address")
	}
	secret := strings.TrimSpace(lookup("AGENT_SERVICE_SECRET"))
	if len(secret) < agentServiceSecretMinimum {
		return agentService{}, errors.New("AGENT_SERVICE_SECRET must be at least 32 characters when AGENT_SERVICE_URL is set")
	}
	proxy := &httputil.ReverseProxy{
		Rewrite: func(request *httputil.ProxyRequest) {
			request.SetURL(target)
			request.Out.Header["X-Forwarded-For"] = request.In.Header["X-Forwarded-For"]
			request.Out.Header.Del(agentServiceSecretHeader)
		},
		ErrorHandler: func(w http.ResponseWriter, _ *http.Request, err error) {
			slog.Error("agent service unreachable", "error", err)
			http.Error(w, "service unavailable", http.StatusBadGateway)
		},
	}
	return agentService{proxy: proxy, secret: secret}, nil
}

func (service agentService) sent(r *http.Request) bool {
	given := r.Header.Get(agentServiceSecretHeader)
	return service.secret != "" && subtle.ConstantTimeCompare([]byte(given), []byte(service.secret)) == 1
}
