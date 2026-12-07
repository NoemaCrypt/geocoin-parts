package api

import (
	"bytes"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"geocoin.parts/backend/internal/chain"
)

const testUnit = "abababababababababababababababababababababababababababababababab"

func newScanServer(t *testing.T, perUnit, perIP int, key string) (*Server, http.Handler) {
	t.Helper()
	srv := &Server{Chain: chain.New(), ScanLog: filepath.Join(t.TempDir(), "scans.jsonl")}
	if err := srv.SetScanProtection(perUnit, perIP, time.Minute, key); err != nil {
		t.Fatalf("SetScanProtection: %v", err)
	}
	return srv, srv.Router()
}

func postScan(h http.Handler, body string, headers map[string]string) *httptest.ResponseRecorder {
	req := httptest.NewRequest(http.MethodPost, "/api/scan", bytes.NewBufferString(body))
	req.Header.Set("Content-Type", "application/json")
	for k, v := range headers {
		req.Header.Set(k, v)
	}
	w := httptest.NewRecorder()
	h.ServeHTTP(w, req)
	return w
}

func scanBody(unit string, lat, lon float64, ts int64) string {
	b, _ := json.Marshal(map[string]any{"unit_id": unit, "lat": lat, "lon": lon, "ts": ts})
	return string(b)
}

func TestScanRateLimitPerUnit(t *testing.T) {
	_, h := newScanServer(t, 2, 100, "")
	if code := postScan(h, scanBody(testUnit, 40.4, -3.7, 0), nil).Code; code != 200 {
		t.Fatalf("скан 1: код %d, ожидался 200", code)
	}
	if code := postScan(h, scanBody(testUnit, 40.4, -3.7, 0), nil).Code; code != 200 {
		t.Fatalf("скан 2: код %d, ожидался 200", code)
	}
	w := postScan(h, scanBody(testUnit, 40.4, -3.7, 0), nil)
	if w.Code != 429 {
		t.Fatalf("скан 3: код %d, ожидался 429 (лимит на упаковку)", w.Code)
	}
	if w.Header().Get("Retry-After") == "" {
		t.Fatalf("нет заголовка Retry-After")
	}
	if !strings.Contains(w.Body.String(), "SCAN_RATE_LIMITED") {
		t.Fatalf("тело ответа без кода ошибки: %s", w.Body.String())
	}
	// другая упаковка — свой счётчик
	other := strings.Repeat("cd", 32)
	if code := postScan(h, scanBody(other, 41.3, 2.1, 0), nil).Code; code != 200 {
		t.Fatalf("другая упаковка: код %d, ожидался 200", code)
	}
}

func TestScanRateLimitPerAddress(t *testing.T) {
	_, h := newScanServer(t, 100, 2, "")
	units := []string{strings.Repeat("11", 32), strings.Repeat("22", 32), strings.Repeat("33", 32)}
	for i := 0; i < 2; i++ {
		if code := postScan(h, scanBody(units[i], 40.4, -3.7, 0), nil).Code; code != 200 {
			t.Fatalf("скан %d: код %d, ожидался 200", i+1, code)
		}
	}
	if code := postScan(h, scanBody(units[2], 40.4, -3.7, 0), nil).Code; code != 429 {
		t.Fatalf("третий адрес-скан: код %d, ожидался 429 (лимит на адрес)", code)
	}
	// другой адрес — свой счётчик
	if code := postScan(h, scanBody(units[2], 40.4, -3.7, 0), map[string]string{"X-Real-IP": "203.0.113.9"}).Code; code != 200 {
		t.Fatalf("другой адрес: код %d, ожидался 200", code)
	}
}

func TestScanRejectsInvalidCoordinates(t *testing.T) {
	_, h := newScanServer(t, 0, 0, "")
	if code := postScan(h, scanBody(testUnit, 91, 0, 0), nil).Code; code != 400 {
		t.Fatalf("широта 91: код %d, ожидался 400", code)
	}
	if code := postScan(h, scanBody(testUnit, 0, 181, 0), nil).Code; code != 400 {
		t.Fatalf("долгота 181: код %d, ожидался 400", code)
	}
}

func TestScanRequiresScannerTokenWhenKeySet(t *testing.T) {
	key := "00112233445566778899aabbccddeeff"
	srv, h := newScanServer(t, 0, 0, key)
	now := time.Now().Unix()

	if code := postScan(h, scanBody(testUnit, 40.4, -3.7, now), nil).Code; code != 401 {
		t.Fatalf("без токена: код %d, ожидался 401", code)
	}
	wrong := postScan(h, scanBody(testUnit, 40.4, -3.7, now), map[string]string{"X-Scan-Token": strings.Repeat("00", 32)})
	if wrong.Code != 401 {
		t.Fatalf("чужой токен: код %d, ожидался 401", wrong.Code)
	}
	stale := now - 900
	token := scanToken(srv.ScanKey, testUnit, 40.4, -3.7, stale)
	if code := postScan(h, scanBody(testUnit, 40.4, -3.7, stale), map[string]string{"X-Scan-Token": token}).Code; code != 401 {
		t.Fatalf("просроченный скан: код %d, ожидался 401", code)
	}
	good := scanToken(srv.ScanKey, testUnit, 40.4, -3.7, now)
	if code := postScan(h, scanBody(testUnit, 40.4, -3.7, now), map[string]string{"X-Scan-Token": good}).Code; code != 200 {
		t.Fatalf("верный токен: код %d, ожидался 200", code)
	}
}

func TestSetScanProtectionRejectsShortKey(t *testing.T) {
	srv := &Server{Chain: chain.New(), ScanLog: filepath.Join(t.TempDir(), "scans.jsonl")}
	if err := srv.SetScanProtection(10, 10, time.Minute, "aabb"); err == nil {
		t.Fatalf("короткий ключ должен быть отвергнут")
	}
}
