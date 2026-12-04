package main

import (
	"context"
	"encoding/json"
	"errors"
	"flag"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"tailscale.com/ipn/ipnstate"
	"tailscale.com/tsnet"
)

type event struct {
	Event   string `json:"event"`
	Detail  string `json:"detail,omitempty"`
	URL     string `json:"url,omitempty"`
	BaseURL string `json:"baseUrl,omitempty"`
}

func main() {
	stateDir := flag.String("state-dir", "", "directory for the embedded node identity")
	hostname := flag.String("hostname", "gemini-bridge", "embedded node hostname")
	rawTarget := flag.String("target", "", "LocalBridge listener on IPv4 loopback")
	flag.Parse()

	encoder := json.NewEncoder(os.Stdout)
	report := func(e event) error { return encoder.Encode(e) }
	target, err := parseTarget(*rawTarget)
	if err != nil || !validHostname(*hostname) || !filepath.IsAbs(*stateDir) || flag.NArg() != 0 {
		_ = report(event{Event: "error", Detail: "内置节点参数无效：请检查节点名称、状态目录与回环地址"})
		os.Exit(1)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	go func() {
		_, _ = io.Copy(io.Discard, os.Stdin)
		cancel()
	}()

	key := os.Getenv("TS_AUTHKEY")
	for _, name := range []string{"TS_AUTHKEY", "TS_AUTH_KEY", "TS_CLIENT_SECRET", "TS_CLIENT_ID", "TS_ID_TOKEN", "TS_AUDIENCE", "TS_CONTROL_URL", "TSNET_FORCE_LOGIN"} {
		_ = os.Unsetenv(name)
	}
	if err := run(ctx, *stateDir, *hostname, key, target, report); err != nil && ctx.Err() == nil {
		_ = report(event{Event: "error", Detail: err.Error()})
		os.Exit(1)
	}
}

func parseTarget(raw string) (*url.URL, error) {
	target, err := url.Parse(raw)
	if err != nil || target.Scheme != "http" || target.Hostname() != "127.0.0.1" ||
		target.User != nil || target.RawQuery != "" || target.ForceQuery || target.Fragment != "" ||
		(target.Path != "" && target.Path != "/") || target.RawPath != "" {
		return nil, errors.New("target must be an HTTP loopback origin")
	}
	port, err := strconv.ParseUint(target.Port(), 10, 16)
	if err != nil || port == 0 {
		return nil, errors.New("invalid loopback port")
	}
	target.Path = ""
	return target, nil
}

func validHostname(host string) bool {
	if len(host) < 1 || len(host) > 63 || host[0] == '-' || host[len(host)-1] == '-' {
		return false
	}
	for _, ch := range host {
		if !(ch >= 'a' && ch <= 'z' || ch >= '0' && ch <= '9' || ch == '-') {
			return false
		}
	}
	return true
}

func run(ctx context.Context, dir, hostname, key string, target *url.URL, report func(event) error) error {
	if err := report(event{Event: "starting", Detail: "正在初始化内置 Tailscale 节点…"}); err != nil {
		return err
	}
	if ctx.Err() != nil {
		return ctx.Err()
	}
	srv := &tsnet.Server{
		Dir: dir, Hostname: hostname, AuthKey: key,
		// SDK diagnostics may contain the browser login URL or credential context.
		Logf: func(string, ...any) {}, UserLogf: func(string, ...any) {},
	}
	if err := srv.Start(); err != nil {
		return errors.New("无法启动内置 Tailscale 节点，请检查节点状态目录")
	}
	defer srv.Close()
	client, err := srv.LocalClient()
	if err != nil {
		return errors.New("无法读取内置 Tailscale 节点状态")
	}

	ticker := time.NewTicker(400 * time.Millisecond)
	defer ticker.Stop()
	loginURL := ""
	previousState := ""
	var publicHost string
	for publicHost == "" {
		status, err := client.StatusWithoutPeers(ctx)
		if err != nil {
			return errors.New("无法读取内置 Tailscale 节点状态")
		}
		if status.AuthURL != "" && status.AuthURL != loginURL {
			loginURL = status.AuthURL
			if err := report(event{Event: "auth_url", URL: loginURL}); err != nil {
				return err
			}
		}
		if status.BackendState == "Running" && status.Self != nil {
			// ListenFunnel publishes the first certificate domain from node status.
			if len(status.CertDomains) == 0 {
				return errors.New("节点没有可用的 HTTPS 域名，请启用 Tailnet 的 MagicDNS 和 HTTPS")
			}
			publicHost = strings.TrimSuffix(status.CertDomains[0], ".")
			if !strings.HasSuffix(publicHost, ".ts.net") {
				return errors.New("未取得节点的 .ts.net 域名，请确认 Tailnet 已启用 MagicDNS 和 HTTPS")
			}
			break
		}
		if status.BackendState == "NeedsMachineAuth" && previousState != status.BackendState {
			if err := report(event{Event: "starting", Detail: "Tailscale 节点等待管理员批准"}); err != nil {
				return err
			}
		}
		previousState = status.BackendState
		select {
		case <-ctx.Done():
			return ctx.Err()
		case <-ticker.C:
		}
	}

	if ctx.Err() != nil {
		return ctx.Err()
	}
	listener, err := srv.ListenFunnel("tcp", ":443", tsnet.FunnelOnly())
	if err != nil {
		return errors.New("无法启用 Funnel，请确认 Tailnet 已开启 HTTPS 并授予此节点 funnel 权限")
	}
	defer listener.Close()
	server := &http.Server{
		Handler:           reverseProxy(target, publicHost),
		ReadHeaderTimeout: 8 * time.Second,
		IdleTimeout:       30 * time.Second,
		MaxHeaderBytes:    32 * 1024,
		ErrorLog:          log.New(io.Discard, "", 0),
	}
	done := make(chan error, 1)
	go func() { done <- server.Serve(listener) }()
	defer server.Close()
	ready := event{Event: "ready", BaseURL: "https://" + publicHost}
	current := connectionStatus(ctx, client.StatusWithoutPeers, target.Host, ready)
	if err := report(current); err != nil {
		return err
	}

	ticker.Reset(2 * time.Second)
	for {
		select {
		case <-ctx.Done():
			shutdown, cancel := context.WithTimeout(context.Background(), 600*time.Millisecond)
			defer cancel()
			_ = server.Shutdown(shutdown)
			return nil
		case err := <-done:
			if errors.Is(err, http.ErrServerClosed) {
				return nil
			}
			return errors.New("内置 Funnel 的 HTTPS 服务已停止")
		case <-ticker.C:
			next := connectionStatus(ctx, client.StatusWithoutPeers, target.Host, ready)
			if next != current {
				if err := report(next); err != nil {
					return err
				}
				current = next
			}
		}
	}
}

func connectionStatus(ctx context.Context, statusWithoutPeers func(context.Context) (*ipnstate.Status, error), target string, ready event) event {
	probe, cancel := context.WithTimeout(ctx, time.Second)
	defer cancel()
	status, err := statusWithoutPeers(probe)
	if err == nil && status.BackendState != "Running" && status.AuthURL != "" {
		return event{Event: "auth_url", URL: status.AuthURL}
	}
	if err != nil || status.BackendState != "Running" {
		return event{Event: "reconnecting", Detail: "正在重新连接内置 Tailscale 节点"}
	}
	var dialer net.Dialer
	connection, err := dialer.DialContext(probe, "tcp", target)
	if err != nil {
		return event{Event: "reconnecting", Detail: "等待本机回环监听恢复"}
	}
	_ = connection.Close()
	return ready
}

func reverseProxy(target *url.URL, publicHost string) http.Handler {
	transport := http.DefaultTransport.(*http.Transport).Clone()
	transport.Proxy = nil
	proxy := &httputil.ReverseProxy{
		Transport: transport,
		Rewrite: func(req *httputil.ProxyRequest) {
			req.SetURL(target)
			req.Out.Host = req.In.Host
		},
		ErrorLog: log.New(io.Discard, "", 0),
		ErrorHandler: func(w http.ResponseWriter, _ *http.Request, _ error) {
			http.Error(w, "LocalBridge is unavailable", http.StatusBadGateway)
		},
	}

	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if !strings.EqualFold(r.Host, publicHost) {
			http.Error(w, "Unexpected Funnel host", http.StatusMisdirectedRequest)
			return
		}
		proxy.ServeHTTP(w, r)
	})
}
