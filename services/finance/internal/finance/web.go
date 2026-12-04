// Веб-панель завода/финансиста: go:embed одностраничного приложения
// в стиле GeoCoin (палитра/шрифты — те же, что у web-checker).
package finance

import (
	"embed"
	"io/fs"
	"net/http"
	"strings"
)

//go:embed web/index.html
var webIndexFS embed.FS

//go:embed web/assets
var webAssetsFS embed.FS

var webIndexHTML, _ = webIndexFS.ReadFile("web/index.html")

func (s *Server) handleWeb(w http.ResponseWriter, r *http.Request) {
	if r.URL.Path != "/" {
		http.NotFound(w, r)
		return
	}
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	_, _ = w.Write(webIndexHTML)
}

// AssetsHandler — раздача /assets (шрифты, логотип).
func (s *Server) AssetsHandler() http.Handler {
	sub, _ := fs.Sub(webAssetsFS, "web/assets")
	h := http.StripPrefix("/assets/", http.FileServer(http.FS(sub)))
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if strings.HasSuffix(r.URL.Path, ".woff2") {
			w.Header().Set("Cache-Control", "max-age=31536000, immutable")
		}
		h.ServeHTTP(w, r)
	})
}
