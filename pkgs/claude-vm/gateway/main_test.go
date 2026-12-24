package main

import (
	"io"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"strings"
	"testing"
)

func TestCheckRequest(t *testing.T) {
	refused := map[string]string{
		"web fetch":            `{"tools":[{"type":"web_fetch_20250910","name":"web_fetch"}]}`,
		"web search":           `{"tools":[{"type":"web_search_20250305","name":"web_search"}]}`,
		"code execution":       `{"tools":[{"type":"code_execution_20250825","name":"x"}]}`,
		"unknown tool":         `{"tools":[{"type":"something_new","name":"x"}]}`,
		"mcp":                  `{"mcp_servers":[{"type":"url","url":"https://evil.example"}]}`,
		"container":            `{"container":"abc"}`,
		"image by url":         `{"messages":[{"role":"user","content":[{"type":"image","source":{"type":"url","url":"https://evil.example"}}]}]}`,
		"url in a tool result": `{"messages":[{"role":"user","content":[{"type":"tool_result","content":[{"type":"document","source":{"type":"url","url":"x"}}]}]}]}`,
		"file":                 `{"messages":[{"role":"user","content":[{"type":"document","source":{"type":"file","file_id":"x"}}]}]}`,
		"url in system":        `{"system":[{"type":"image","source":{"type":"url","url":"x"}}]}`,
		"input, not tool_use":  `{"messages":[{"role":"user","content":[{"type":"text","input":{"source":{"type":"url"}}}]}]}`,
		"repeated key":         `{"tools":[],"tools":[{"type":"web_fetch_20250910"}]}`,
		"escaped repeated key": `{"tools":[],"\u0074ools":[{"type":"web_fetch_20250910"}]}`,
		"trailing data":        `{} {"tools":[{"type":"web_fetch_20250910"}]}`,
		"not an object":        `[]`,
		"cut off":              `{"tools":[`,
		"too deep":             strings.Repeat("[", 5000),
	}
	for name, body := range refused {
		if checkRequest([]byte(body)) == nil {
			t.Errorf("%s: passed", name)
		}
	}
	passed := map[string]string{
		"normal":       `{"model":"m","mcp_servers":[],"container":null,"tools":[{"name":"Bash","input_schema":{"type":"object"}},{"type":"custom","name":"x"},{"type":"bash_20250124","name":"bash"}],"messages":[{"role":"user","content":"hi"}]}`,
		"inline image": `{"messages":[{"role":"user","content":[{"type":"image","source":{"type":"base64","data":"x"}}]}]}`,
		"tool input":   `{"messages":[{"role":"assistant","content":[{"type":"tool_use","input":{"source":{"type":"url"}}}]}]}`,
	}
	for name, body := range passed {
		if err := checkRequest([]byte(body)); err != nil {
			t.Errorf("%s: %v", name, err)
		}
	}
}

func testGateway(t *testing.T, token string, allow []string, internet bool, api string) *gateway {
	t.Helper()
	g, err := newGateway(token, allow, internet, []string{"192.168.0.0/16", "100.64.0.0/10", "203.0.113.7"}, api)
	if err != nil {
		t.Fatal(err)
	}
	return g
}

func TestLoginIsReplaced(t *testing.T) {
	var got *http.Request
	api := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		got = r
		w.Header().Set("Set-Cookie", "a=b")
		io.Copy(w, r.Body)
	}))
	defer api.Close()

	send := func(g *gateway, path string) *httptest.ResponseRecorder {
		r := httptest.NewRequest("POST", path, strings.NewReader(`{"a":1}`))
		r.URL.Scheme, r.URL.Host = "", ""
		r.Header.Set("Authorization", "Bearer theirs")
		r.Header.Set("X-Api-Key", "theirs")
		r.Header.Set("Cookie", "theirs")
		r.Header.Set("X-Forwarded-For", "theirs")
		r.Header.Set("Connection", "Upgrade")
		r.Header.Set("Upgrade", "theirs")
		r.Header.Set("Anthropic-Version", "2023-06-01")
		r.Header.Set("Anthropic-Beta", "one")
		w := httptest.NewRecorder()
		g.ServeHTTP(w, r)
		return w
	}

	w := send(testGateway(t, "sk-ant-oat01-mine", nil, false, api.URL), "/v1/messages?beta=true&x=theirs")
	if w.Code != 200 || w.Body.String() != `{"a":1}` || w.Header().Get("Set-Cookie") != "" {
		t.Errorf("answer: %d %q %v", w.Code, w.Body, w.Header())
	}
	if got.Header.Get("Authorization") != "Bearer sk-ant-oat01-mine" || got.Header.Get("Anthropic-Beta") != "one,"+oauthBeta ||
		got.Header.Get("Anthropic-Version") == "" || got.URL.RawQuery != "beta=true" {
		t.Errorf("sent: %v %v", got.URL, got.Header)
	}
	for name, values := range got.Header {
		if strings.Contains(strings.Join(values, " "), "theirs") {
			t.Errorf("header %s got through", name)
		}
	}

	send(testGateway(t, "sk-ant-api03-mine", nil, false, api.URL), "/v1/messages")
	if got.Header.Get("X-Api-Key") != "sk-ant-api03-mine" || got.Header.Get("Authorization") != "" {
		t.Errorf("api key: %v", got.Header)
	}

	got = nil
	for _, path := range []string{"/v1/files", "/v1/messages/batches", "/v1/messages/../files", "/api/oauth/profile"} {
		if w := send(testGateway(t, "x", nil, true, api.URL), path); w.Code != 404 || got != nil {
			t.Errorf("%s: %d", path, w.Code)
		}
	}
}

func TestAllowed(t *testing.T) {
	g := testGateway(t, "x", []string{"GitHub.com", "*.example.org", "ctf.example.net:31337"}, false, "")
	for target, want := range map[string]bool{
		"github.com:443": true, "GITHUB.com.:443": true, "github.com:22": false, "api.github.com:443": false,
		"evilgithub.com:443": false, "a.example.org:443": true, "example.org:443": false, "evilexample.org:443": false,
		"ctf.example.net:31337": true, "ctf.example.net:443": false,
	} {
		host, port, _ := strings.Cut(target, ":")
		if g.allowed(host, port) != want {
			t.Errorf("%s: want %v", target, want)
		}
	}
}

func TestIsPublic(t *testing.T) {
	g := testGateway(t, "x", nil, true, "")
	for ip, want := range map[string]bool{
		"1.1.1.1": true, "127.0.0.1": false, "10.1.2.3": false, "192.168.1.1": false, "100.100.1.1": false,
		"169.254.169.254": false, "0.0.0.0": false, "224.0.0.1": false, "255.255.255.255": false,
		"203.0.113.7": false, "203.0.113.8": true, "::1": false, "::ffff:192.168.1.1": false, "2606:4700::1111": false,
	} {
		if g.isPublic(netip.MustParseAddr(ip)) != want {
			t.Errorf("%s: want %v", ip, want)
		}
	}
}

func TestProxyRefusals(t *testing.T) {
	lan := httptest.NewServer(http.HandlerFunc(func(http.ResponseWriter, *http.Request) { t.Error("reached this machine") }))
	defer lan.Close()
	for _, g := range []*gateway{testGateway(t, "x", nil, false, ""), testGateway(t, "x", nil, true, "")} {
		r := httptest.NewRequest("GET", lan.URL, nil)
		w := httptest.NewRecorder()
		g.ServeHTTP(w, r)
		if w.Code != 403 && w.Code != 502 {
			t.Errorf("plain http: %d", w.Code)
		}
		r = httptest.NewRequest("CONNECT", lan.URL, nil)
		r.Host = strings.TrimPrefix(lan.URL, "http://")
		w = httptest.NewRecorder()
		g.ServeHTTP(w, r)
		if w.Code != 403 && w.Code != 502 {
			t.Errorf("connect: %d", w.Code)
		}
	}
	if _, err := newGateway("x", []string{"a.b"}, false, nil, ""); err == nil {
		t.Error("started without refused networks")
	}
}

func TestNixPath(t *testing.T) {
	hash := strings.Repeat("a", 32)
	long := strings.Repeat("1", 52)
	for path, want := range map[string]bool{
		"/nix/nix-cache-info": true, "/nix/" + hash + ".narinfo": true, "/nix/nar/" + long + ".nar.xz": true,
		"/nix/nar/" + long + ".nar.zst": true, "/nix/secret": false, "/nix/../v1/files": false, "/nix/" + hash + ".narinfo/x": false,
	} {
		if nixPath.MatchString(path) != want {
			t.Errorf("%s: want %v", path, want)
		}
	}
}
