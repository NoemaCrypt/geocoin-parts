package api

import (
	"crypto/hmac"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"net"
	"net/http"
	"strings"
	"sync"
	"time"
)

// rateLimiter — скользящее окно по ключу (unit_id или IP). Держится в памяти
// процесса: для одного чекера этого достаточно, состояние не нужно переживать
// перезапуск. Ключи с истёкшими отметками вычищаются на каждом вызове.
type rateLimiter struct {
	mu     sync.Mutex
	window time.Duration
	max    int
	hits   map[string][]int64
}

func newRateLimiter(window time.Duration, max int) *rateLimiter {
	return &rateLimiter{window: window, max: max, hits: map[string][]int64{}}
}

// allow — true, если по ключу в окне меньше max событий; иначе false и
// сколько секунд ждать до освобождения слота.
func (l *rateLimiter) allow(key string, now time.Time) (bool, int) {
	if l == nil || l.max <= 0 {
		return true, 0
	}
	cutoff := now.Add(-l.window).Unix()
	l.mu.Lock()
	defer l.mu.Unlock()
	old := l.hits[key]
	kept := old[:0]
	for _, ts := range old {
		if ts > cutoff {
			kept = append(kept, ts)
		}
	}
	if len(kept) >= l.max {
		wait := kept[0] + int64(l.window.Seconds()) - now.Unix()
		if wait < 1 {
			wait = 1
		}
		l.hits[key] = kept
		return false, int(wait)
	}
	l.hits[key] = append(kept, now.Unix())
	return true, 0
}

// clientIP — адрес сканера. За nginx/Cloudflare первым приходит X-Real-IP или
// первый адрес X-Forwarded-For; иначе RemoteAddr.
func clientIP(r *http.Request) string {
	if ip := strings.TrimSpace(r.Header.Get("X-Real-IP")); ip != "" {
		return ip
	}
	if fwd := r.Header.Get("X-Forwarded-For"); fwd != "" {
		if i := strings.IndexByte(fwd, ','); i > 0 {
			return strings.TrimSpace(fwd[:i])
		}
		return strings.TrimSpace(fwd)
	}
	if host, _, err := net.SplitHostPort(r.RemoteAddr); err == nil {
		return host
	}
	return r.RemoteAddr
}

// scanToken — HMAC-SHA256 от «unit_id|lat|lon|ts»: сканер (аптека, дистрибьютор)
// доказывает, что координаты пришли от него, а не подброшены из браузера.
// Включается флагом -scan-key, по умолчанию выключен: публичный чекер сканов
// токен не присылает.
func scanToken(key []byte, unitID string, lat, lon float64, ts int64) string {
	mac := hmac.New(sha256.New, key)
	fmt.Fprintf(mac, "%s|%.6f|%.6f|%d", unitID, lat, lon, ts)
	return hex.EncodeToString(mac.Sum(nil))
}
