package node

import (
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

// v3GateServer отвечает на всё, кроме getaccountingcheckpointv3info, ошибкой
// метода — так ведёт себя нода без сетевого апгрейда.
func v3GateServer(t *testing.T, body string) *Client {
	t.Helper()
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Method string `json:"method"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Fatalf("decode: %v", err)
		}
		if req.Method != "getaccountingcheckpointv3info" {
			t.Fatalf("неожиданный метод: %s", req.Method)
		}
		if body == "" {
			w.Write([]byte(`{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"Method not found"}}`))
			return
		}
		w.Write([]byte(`{"jsonrpc":"2.0","id":1,"result":` + body + `}`))
	}))
	t.Cleanup(srv.Close)
	return NewClient(srv.URL, "u", "p", "", "")
}

func TestV3ReadyRefusesWithoutNodeSupport(t *testing.T) {
	c := v3GateServer(t, "")
	a := &Anchorer{Client: c, MetadataV3: true}
	err := a.V3Ready()
	if err == nil || !strings.Contains(err.Error(), "не знает") {
		t.Fatalf("ожидали отказ при отсутствии метода, получили %v", err)
	}
}

func TestV3ReadyRefusesWhenNodeNotReady(t *testing.T) {
	c := v3GateServer(t, `{"ready":false,"enabled":false,"reason":"network upgrade pending"}`)
	a := &Anchorer{Client: c, MetadataV3: true}
	err := a.V3Ready()
	if err == nil || !strings.Contains(err.Error(), "не готова") {
		t.Fatalf("ожидали отказ, получили %v", err)
	}
}

func TestV3ReadyRefusesBeforeActivationHeight(t *testing.T) {
	c := v3GateServer(t, `{"ready":true,"enabled":true,"activation_height":900000,"height":899999}`)
	a := &Anchorer{Client: c, MetadataV3: true}
	err := a.V3Ready()
	if err == nil || !strings.Contains(err.Error(), "активируется") {
		t.Fatalf("ожидали отказ до высоты активации, получили %v", err)
	}
}

func TestV3ReadyAllowsAfterNodeConfirmation(t *testing.T) {
	c := v3GateServer(t, `{"ready":true,"enabled":true,"activation_height":900000,"height":900000}`)
	a := &Anchorer{Client: c, MetadataV3: true}
	if err := a.V3Ready(); err != nil {
		t.Fatalf("ожидали разрешение, получили %v", err)
	}
}

func TestV3ReadyRefusesWhenFlagOff(t *testing.T) {
	a := &Anchorer{MetadataV3: false}
	if err := a.V3Ready(); err == nil {
		t.Fatal("без -anchor-metadata v3 должен быть запрещён")
	}
}
