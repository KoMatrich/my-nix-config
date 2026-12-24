// claude-vm-gateway is the only way out of the claude-vm virtual machine.
//
// It listens on a unix socket and offers the VM three things:
//
//	/v1/messages   the Claude API. The login is added here, so the VM never
//	               holds it, and any other login the VM sends is dropped.
//	/nix/...       cache.nixos.org, read-only.
//	CONNECT, http  a proxy, only for hosts named with -allow, or every public
//	               address with -internet.
//
// Everything the VM sends is untrusted. Without -internet, Claude API requests
// that would make Anthropic's servers contact an address chosen by the VM (web
// fetch, remote MCP servers, images by URL) are refused too: they would be a
// way to send data out.
package main

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"net"
	"net/http"
	"net/http/httputil"
	"net/netip"
	"net/url"
	"os"
	"regexp"
	"slices"
	"strings"
	"syscall"
	"time"
)

const (
	maxBody       = 40 << 20 // the API itself stops at 32 MB
	maxAPICalls   = 16       // each one can hold maxBody in memory
	maxProxyConns = 256
	oauthBeta     = "oauth-2025-04-20"
)

type gateway struct {
	token    string
	allow    []string
	internet bool
	refused  []netip.Prefix

	apiSlots   chan struct{}
	proxySlots chan struct{}
	api, nix   *httputil.ReverseProxy
	plain      *httputil.ReverseProxy
}

func main() {
	socket := flag.String("socket", "", "unix socket to listen on")
	allow := flag.String("allow", "", "comma separated host, *.domain or host:port the VM may reach")
	internet := flag.Bool("internet", false, "let the VM reach every public address")
	refuse := flag.String("refuse", "", "comma separated networks that are never reached")
	apiURL := flag.String("api", "https://api.anthropic.com", "Claude API (changed only by tests)")
	flag.Parse()

	// On stdin, because arguments are visible to every process.
	token, err := io.ReadAll(io.LimitReader(os.Stdin, 4096))
	if err != nil {
		log.Fatal("read login: ", err)
	}
	g, err := newGateway(strings.TrimSpace(string(token)), splitList(*allow), *internet, splitList(*refuse), *apiURL)
	if err != nil {
		log.Fatal(err)
	}
	ln, err := net.Listen("unix", *socket)
	if err != nil {
		log.Fatal(err)
	}
	server := &http.Server{Handler: g, ReadHeaderTimeout: 30 * time.Second, MaxHeaderBytes: 64 << 10}
	log.Fatal(server.Serve(ln))
}

func splitList(s string) []string {
	return strings.FieldsFunc(s, func(r rune) bool { return r == ',' || r == ' ' })
}

func newGateway(token string, allow []string, internet bool, refuse []string, apiURL string) (*gateway, error) {
	if token == "" {
		return nil, errors.New("no login on stdin")
	}
	g := &gateway{
		token:      token,
		internet:   internet,
		apiSlots:   make(chan struct{}, maxAPICalls),
		proxySlots: make(chan struct{}, maxProxyConns),
	}
	for _, entry := range allow {
		g.allow = append(g.allow, strings.ToLower(entry))
	}
	for _, network := range refuse {
		prefix, err := parsePrefix(network)
		if err != nil {
			return nil, err
		}
		g.refused = append(g.refused, prefix)
	}
	if (internet || len(allow) > 0) && len(g.refused) == 0 {
		return nil, errors.New("-allow and -internet need -refuse, or the LAN would be open")
	}

	api, err := url.Parse(apiURL)
	if err != nil {
		return nil, err
	}
	g.api = &httputil.ReverseProxy{
		Rewrite:        func(r *httputil.ProxyRequest) { g.rewriteAPI(r, api) },
		ModifyResponse: dropCookies,
		ErrorHandler:   upstreamFailed,
		FlushInterval:  -1,
	}
	g.nix = &httputil.ReverseProxy{
		Rewrite: func(r *httputil.ProxyRequest) {
			r.Out.URL = &url.URL{Scheme: "https", Host: "cache.nixos.org", Path: strings.TrimPrefix(r.In.URL.Path, "/nix")}
			r.Out.Host = ""
			r.Out.Header = http.Header{"User-Agent": {"claude-vm"}}
		},
		ErrorHandler: upstreamFailed,
	}
	g.plain = &httputil.ReverseProxy{
		Rewrite: func(*httputil.ProxyRequest) {},
		Transport: &http.Transport{
			DialContext: func(ctx context.Context, _, addr string) (net.Conn, error) { return g.dial(ctx, addr) },
		},
		ErrorHandler: upstreamFailed,
	}
	return g, nil
}

func parsePrefix(s string) (netip.Prefix, error) {
	if !strings.Contains(s, "/") {
		s += "/32"
	}
	prefix, err := netip.ParsePrefix(s)
	return prefix.Masked(), err
}

func (g *gateway) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	switch {
	case r.Method == http.MethodConnect:
		g.connect(w, r)
	case r.URL.IsAbs():
		g.plainHTTP(w, r)
	case strings.HasPrefix(r.URL.Path, "/nix/"):
		g.nixCache(w, r)
	case r.URL.Path == "/": // Claude Code checks whether the API is there
		w.WriteHeader(http.StatusOK)
	default:
		g.claudeAPI(w, r)
	}
}

// ---- Claude API ----

func (g *gateway) claudeAPI(w http.ResponseWriter, r *http.Request) {
	if r.Method != http.MethodPost || (r.URL.Path != "/v1/messages" && r.URL.Path != "/v1/messages/count_tokens") {
		apiError(w, http.StatusNotFound, "claude-vm only passes on /v1/messages")
		return
	}
	g.apiSlots <- struct{}{}
	defer func() { <-g.apiSlots }()

	// A compressed body could not be checked.
	if r.Header.Get("Content-Encoding") != "" {
		apiError(w, http.StatusBadRequest, "claude-vm: compressed requests are refused")
		return
	}
	body, err := io.ReadAll(http.MaxBytesReader(w, r.Body, maxBody))
	if err != nil {
		apiError(w, http.StatusRequestEntityTooLarge, "claude-vm: request too large")
		return
	}
	if !g.internet {
		if err := checkRequest(body); err != nil {
			log.Printf("refused API request: %v", err)
			apiError(w, http.StatusBadRequest, "claude-vm: "+err.Error()+" (possible only with `claude-vm --internet`)")
			return
		}
	}
	r.Body = io.NopCloser(bytes.NewReader(body))
	r.ContentLength = int64(len(body))
	r.TransferEncoding = nil
	g.api.ServeHTTP(w, r)
}

var passedHeaders = regexp.MustCompile(`^(Accept|Content-Type|User-Agent|X-App|Anthropic-.+|X-Stainless-.+|X-Claude-.+)$`)

func (g *gateway) rewriteAPI(r *httputil.ProxyRequest, api *url.URL) {
	r.Out.URL = &url.URL{Scheme: api.Scheme, Host: api.Host, Path: r.In.URL.Path}
	if r.In.URL.Query().Get("beta") == "true" {
		r.Out.URL.RawQuery = "beta=true"
	}
	r.Out.Host = ""
	// Only known headers, so no second login (X-Api-Key) can get through: with
	// one, the VM could use a stranger's account as a drop box.
	header := http.Header{}
	for name, values := range r.In.Header {
		if passedHeaders.MatchString(name) {
			header[name] = values
		}
	}
	if strings.HasPrefix(g.token, "sk-ant-api") {
		header.Set("X-Api-Key", g.token)
	} else {
		header.Set("Authorization", "Bearer "+g.token)
		if betas := strings.Join(header.Values("Anthropic-Beta"), ","); !strings.Contains(betas, oauthBeta) {
			header.Set("Anthropic-Beta", strings.Trim(betas+","+oauthBeta, ","))
		}
	}
	r.Out.Header = header
}

func dropCookies(r *http.Response) error {
	r.Header.Del("Set-Cookie")
	return nil
}

// Tools that run in the VM. Tools that run at Anthropic (web_search, web_fetch,
// code_execution, mcp_toolset, ...) are not in the list.
var localTools = regexp.MustCompile(`^(custom|(bash|text_editor|memory|computer|tool_search_tool_(regex|bm25))_[0-9]{8})$`)

// checkRequest refuses requests that make Anthropic's servers contact others.
func checkRequest(body []byte) error {
	value, err := strictJSON(body)
	if err != nil {
		return err
	}
	request, ok := value.(map[string]any)
	if !ok {
		return errors.New("request is not a JSON object")
	}
	for _, key := range []string{"mcp_servers", "container"} {
		if v, ok := request[key]; ok && v != nil && !isEmptyList(v) {
			return fmt.Errorf("%q is refused", key)
		}
	}
	tools, _ := request["tools"].([]any)
	for _, t := range tools {
		tool, ok := t.(map[string]any)
		if !ok {
			return errors.New("malformed tool")
		}
		if kind, ok := tool["type"]; ok && kind != nil {
			if name, _ := kind.(string); !localTools.MatchString(name) {
				return fmt.Errorf("tool %.60q runs outside the VM and is refused", fmt.Sprint(kind))
			}
		}
	}
	for _, key := range []string{"messages", "system"} {
		if err := checkSources(request[key]); err != nil {
			return err
		}
	}
	return nil
}

func isEmptyList(v any) bool {
	list, ok := v.([]any)
	return ok && len(list) == 0
}

// checkSources allows content only by value, not as an address to load it from.
func checkSources(v any) error {
	switch v := v.(type) {
	case []any:
		for _, item := range v {
			if err := checkSources(item); err != nil {
				return err
			}
		}
	case map[string]any:
		if source, ok := v["source"].(map[string]any); ok {
			if kind, _ := source["type"].(string); kind != "base64" && kind != "text" && kind != "content" {
				return fmt.Errorf("content from a %.60q source is refused", kind)
			}
		}
		for key, item := range v {
			// What the model passed to a tool: any JSON, never loaded.
			if key == "input" && v["type"] == "tool_use" {
				continue
			}
			if err := checkSources(item); err != nil {
				return err
			}
		}
	}
	return nil
}

// strictJSON refuses repeated keys. Parsers disagree on which one counts, so
// the check could look at a different value than Anthropic's servers do.
func strictJSON(body []byte) (any, error) {
	d := json.NewDecoder(bytes.NewReader(body))
	d.UseNumber()
	value, err := strictValue(d, 0)
	if err != nil {
		return nil, err
	}
	if _, err := d.Token(); err != io.EOF {
		return nil, errors.New("data after the JSON request")
	}
	return value, nil
}

func strictValue(d *json.Decoder, depth int) (any, error) {
	if depth > 200 {
		return nil, errors.New("JSON nested too deeply")
	}
	token, err := d.Token()
	if err != nil {
		return nil, errors.New("invalid JSON")
	}
	switch token {
	case json.Delim('['):
		list := []any{}
		for d.More() {
			item, err := strictValue(d, depth+1)
			if err != nil {
				return nil, err
			}
			list = append(list, item)
		}
		if _, err := d.Token(); err != nil {
			return nil, errors.New("invalid JSON")
		}
		return list, nil
	case json.Delim('{'):
		object := map[string]any{}
		for d.More() {
			name, err := d.Token()
			if err != nil {
				return nil, errors.New("invalid JSON")
			}
			key := name.(string)
			if _, repeated := object[key]; repeated {
				return nil, fmt.Errorf("repeated JSON key %.60q", key)
			}
			if object[key], err = strictValue(d, depth+1); err != nil {
				return nil, err
			}
		}
		if _, err := d.Token(); err != nil {
			return nil, errors.New("invalid JSON")
		}
		return object, nil
	}
	return token, nil
}

func apiError(w http.ResponseWriter, status int, message string) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	json.NewEncoder(w).Encode(map[string]any{
		"type":  "error",
		"error": map[string]string{"type": "invalid_request_error", "message": message},
	})
}

func upstreamFailed(w http.ResponseWriter, _ *http.Request, err error) {
	log.Print("upstream: ", err)
	http.Error(w, "claude-vm: "+err.Error(), http.StatusBadGateway)
}

// ---- Nix cache ----

// Names are hashes, so a request cannot carry a message.
var nixPath = regexp.MustCompile(`^/nix/(nix-cache-info|[0-9a-z]{32}\.(narinfo|ls)|nar/[0-9a-z]{52}(-[0-9a-z]{52})?\.nar(\.(xz|zst|bz2))?)$`)

func (g *gateway) nixCache(w http.ResponseWriter, r *http.Request) {
	if (r.Method != http.MethodGet && r.Method != http.MethodHead) || !nixPath.MatchString(r.URL.Path) {
		http.NotFound(w, r)
		return
	}
	g.nix.ServeHTTP(w, r)
}

// ---- Proxy ----

func (g *gateway) allowed(host, port string) bool {
	if g.internet {
		return true
	}
	host = strings.ToLower(strings.TrimSuffix(host, "."))
	return slices.ContainsFunc(g.allow, func(entry string) bool {
		name, wantPort, hasPort := strings.Cut(entry, ":")
		if hasPort && wantPort != port || !hasPort && port != "443" && port != "80" {
			return false
		}
		if domain, ok := strings.CutPrefix(name, "*"); ok && strings.HasPrefix(domain, ".") {
			return strings.HasSuffix(host, domain)
		}
		return host == name
	})
}

func (g *gateway) refuseProxy(w http.ResponseWriter, target string) {
	log.Printf("refused %.200q", target)
	http.Error(w, fmt.Sprintf("claude-vm: %.200q is not open to this VM; the user can start it with --allow", target), http.StatusForbidden)
}

// dial checks the address that is really connected to, after the name lookup,
// so a public name that points into the LAN does not work either.
func (g *gateway) dial(ctx context.Context, addr string) (net.Conn, error) {
	dialer := net.Dialer{
		Timeout: 15 * time.Second,
		Control: func(_, address string, _ syscall.RawConn) error {
			target, err := netip.ParseAddrPort(address)
			if err != nil {
				return err
			}
			if !g.isPublic(target.Addr()) {
				return errors.New("not a public address")
			}
			return nil
		},
	}
	// IPv4 only: the list of refused networks is IPv4.
	return dialer.DialContext(ctx, "tcp4", addr)
}

func (g *gateway) isPublic(ip netip.Addr) bool {
	ip = ip.Unmap()
	if !ip.Is4() || !ip.IsGlobalUnicast() || ip.IsPrivate() {
		return false
	}
	return !slices.ContainsFunc(g.refused, func(p netip.Prefix) bool { return p.Contains(ip) })
}

func (g *gateway) connect(w http.ResponseWriter, r *http.Request) {
	host, port, err := net.SplitHostPort(r.Host)
	if err != nil || !g.allowed(host, port) {
		g.refuseProxy(w, r.Host)
		return
	}
	g.proxySlots <- struct{}{}
	defer func() { <-g.proxySlots }()

	upstream, err := g.dial(r.Context(), r.Host)
	if err != nil {
		upstreamFailed(w, r, err)
		return
	}
	defer upstream.Close()
	client, buffered, err := http.NewResponseController(w).Hijack()
	if err != nil {
		return
	}
	defer client.Close()
	if _, err := io.WriteString(client, "HTTP/1.1 200 Connection established\r\n\r\n"); err != nil {
		return
	}
	done := make(chan struct{}, 2)
	pass := func(to net.Conn, from io.Reader) {
		io.Copy(to, from)
		// Pass on "nothing more to send" and keep the other direction open.
		if half, ok := to.(interface{ CloseWrite() error }); ok {
			half.CloseWrite()
		}
		done <- struct{}{}
	}
	go pass(upstream, buffered)
	go pass(client, upstream)
	<-done
	<-done
}

func (g *gateway) plainHTTP(w http.ResponseWriter, r *http.Request) {
	port := r.URL.Port()
	if port == "" {
		port = "80"
	}
	if r.URL.Scheme != "http" || !g.allowed(r.URL.Hostname(), port) {
		g.refuseProxy(w, r.URL.Host)
		return
	}
	g.proxySlots <- struct{}{}
	defer func() { <-g.proxySlots }()
	g.plain.ServeHTTP(w, r)
}
