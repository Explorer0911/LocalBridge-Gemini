package main

import (
	"context"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"testing"

	"tailscale.com/ipn/ipnstate"
)

func TestConnectionStatusTracksLoopbackAndNode(t *testing.T) {
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	address := listener.Addr().String()
	ctx := context.Background()
	ready := event{Event: "ready", BaseURL: "https://gemini-bridge.test-tail.ts.net"}
	node := &ipnstate.Status{BackendState: "Running"}
	status := func(context.Context) (*ipnstate.Status, error) { return node, nil }
	if got := connectionStatus(ctx, status, address, ready); got != ready {
		t.Fatalf("expected ready, got %+v", got)
	}
	if err := listener.Close(); err != nil {
		t.Fatal(err)
	}
	if got := connectionStatus(ctx, status, address, ready); got.Event != "reconnecting" {
		t.Fatalf("expected reconnecting, got %+v", got)
	}
	node.BackendState = "NeedsLogin"
	node.AuthURL = "https://login.tailscale.com/a/test"
	if got := connectionStatus(ctx, status, address, ready); got.Event != "auth_url" || got.URL != node.AuthURL {
		t.Fatalf("expected login event, got %+v", got)
	}
}

func TestParseTarget(t *testing.T) {
	if _, err := parseTarget("http://127.0.0.1:38451"); err != nil {
		t.Fatal(err)
	}
	for _, target := range []string{
		"http://localhost:1", "https://127.0.0.1:1", "http://127.0.0.1:0",
		"http://127.0.0.1:65536", "http://user@127.0.0.1:42",
		"http://127.0.0.1:42/mcp", "http://127.0.0.1:42/?", "http://127.0.0.1:42#token",
	} {
		if _, err := parseTarget(target); err == nil {
			t.Fatalf("accepted %s", target)
		}
	}
}

func TestReverseProxyKeepsPublicHostAndMCPRequest(t *testing.T) {
	const host = "gemini-bridge.test-tail.ts.net"
	upstream := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, req *http.Request) {
		payload, _ := io.ReadAll(req.Body)
		if req.Host != host || req.URL.RequestURI() != "/mcp?test=1" || req.Method != http.MethodPost {
			t.Errorf("unexpected upstream request: %s %s %s", req.Host, req.Method, req.URL)
		}
		if req.Header.Get("Authorization") != "Bearer fixture" || string(payload) != "{}" {
			t.Error("missing local MCP request parameters")
		}
		w.Header().Set("Mcp-Session-Id", "fixture-session")
		w.WriteHeader(http.StatusOK)
	}))
	defer upstream.Close()
	target, err := url.Parse(upstream.URL)
	if err != nil {
		t.Fatal(err)
	}
	proxy := reverseProxy(target, host)
	rejected := httptest.NewRecorder()
	proxy.ServeHTTP(rejected, httptest.NewRequest(http.MethodGet, "https://invalid.example/mcp", nil))
	if rejected.Code != http.StatusMisdirectedRequest {
		t.Fatalf("unexpected host status %d", rejected.Code)
	}
	req := httptest.NewRequest(http.MethodPost, "https://"+host+"/mcp?test=1", strings.NewReader("{}"))
	req.Header.Set("Authorization", "Bearer fixture")
	response := httptest.NewRecorder()
	proxy.ServeHTTP(response, req)
	if response.Code != http.StatusOK || response.Header().Get("Mcp-Session-Id") != "fixture-session" {
		t.Fatalf("unexpected response: %d %v", response.Code, response.Header())
	}
}

func TestRunWithClosedStdinContextDoesNotStartNode(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	var events []event
	err := run(ctx, t.TempDir(), "gemini-bridge", "", nil, func(e event) error {
		events = append(events, e)
		return nil
	})
	if err != context.Canceled || len(events) != 1 || events[0].Event != "starting" {
		t.Fatalf("unexpected shutdown during startup: %v %v", err, events)
	}
}
