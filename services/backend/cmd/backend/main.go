// backend — verification backend + mock-цепь для Фазы 0.
//
// Использование:
//
//	go run ./cmd/backend -batches ../../provisioning-out -log ../../provisioning-out/scans.jsonl -addr :8087
//
// Якорит все каталоги с batch.json + units.csv из -batches и поднимает API.
package main

import (
	"flag"
	"log"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"time"

	"geocoin.parts/backend/internal/api"
	"geocoin.parts/backend/internal/chain"
	"geocoin.parts/backend/internal/node"
)

func main() {
	batchesDir := flag.String("batches", "provisioning-out", "каталог с подкаталогами батчей")
	logPath := flag.String("log", "provisioning-out/scans.jsonl", "JSONL-лог сканов (журнал аудита)")
	addr := flag.String("addr", ":8087", "адрес HTTP")

	// якорение в изолированную ноду degree-load
	anchor := flag.Bool("anchor", false, "якорить батчи и погашения в L1 через RPC ноды")
	// Включать только когда ВСЕ ноды сети обновлены: пиры на старой версии
	// отвергнут чекпоинт v3, и якорение встанет.
	anchorMetadata := flag.Bool("anchor-metadata", false, "чекпоинты версии 3 с метаданными реестра (service discovery)")
	dbPath := flag.String("db", "", "каталог Pebble-состояния (по умолчанию <batches>/geocoin-db; \"none\" — без диска)")
	demoScan := flag.Bool("demo-scan", false, "включить кнопку «Демо-скан» в web-checker (только для демо/стендов)")
	scanLimitUnit := flag.Int("scan-limit-unit", 20, "лимит сканов одной упаковки за окно (0 — без лимита)")
	scanLimitIP := flag.Int("scan-limit-ip", 120, "лимит сканов с одного адреса за окно (0 — без лимита)")
	scanLimitWindow := flag.Duration("scan-limit-window", time.Minute, "окно лимитов сканов")
	scanKey := flag.String("scan-key", "", "hex-ключ подписи сканов (X-Scan-Token); пусто — подпись не требуется")
	brand := flag.String("brand", "", "бренд-профиль web-checker (например cantabria); пусто — стандартный GeoCoin Parts")
	rpcURL := flag.String("rpc-url", "http://127.0.0.1:23033/", "RPC ноды GeoCoin")
	rpcUser := flag.String("rpc-user", "admin", "RPC пользователь (admin)")
	rpcPassFile := flag.String("rpc-pass-file", "data/rpc-admin-pass", "файл с RPC паролем")
	keyFile := flag.String("node-key-file", "data/node-key", "файл с приватным ключом владельца (hex32, dev-only)")
	signer := flag.String("signer", "tools/falcon-signer/falcon-signer", "путь к falcon-signer")
	schemaHash := flag.String("schema-hash", "1df5c03de9b074d6768d9c79a97e06f924c11c9d1fbad116ddf3621c2c9e068f", "schema_hash учётного сайдчейна")
	sidechainName := flag.String("sidechain-name", "geocoin-parts-units", "имя учётного сайдчейна")
	sidechainNamespace := flag.String("sidechain-namespace", "parts-units", "namespace учётного сайдчейна (mainnet: глобально уникальное имя)")
	uniqueNamespace := flag.Bool("unique-namespace", true, "добавлять уникальный суффикс к namespace (dev-прогоны; на mainnet — выключить)")
	anchorStatePath := flag.String("anchor-state", "provisioning-out/anchor-state.json", "файл состояния якорения")
	flag.Parse()

	c := chain.New()
	if *dbPath == "" {
		*dbPath = filepath.Join(*batchesDir, "geocoin-db")
	}
	if *dbPath != "none" {
		st, err := chain.Open(*dbPath)
		if err != nil {
			log.Fatalf("состояние: %v", err)
		}
		defer st.Close()
		c.Store = st
	}
	entries, err := os.ReadDir(*batchesDir)
	if err != nil {
		log.Fatal(err)
	}
	var firstRoot string
	for _, e := range entries {
		if !e.IsDir() {
			continue
		}
		dir := filepath.Join(*batchesDir, e.Name())
		if _, err := os.Stat(filepath.Join(dir, "batch.json")); err != nil {
			continue
		}
		b, err := chain.LoadBatch(dir)
		if err != nil {
			log.Printf("батч %s пропущен: %v", e.Name(), err)
			continue
		}
		if err := c.Anchor(b); err != nil {
			log.Fatalf("батч %s: %v", e.Name(), err)
		}
		if firstRoot == "" {
			firstRoot = c.BatchRootHex(b.ID)
		}
		log.Printf("якорен батч %s (%s): %d единиц, root %s", b.ID, b.Label, len(b.Units), c.BatchRootHex(b.ID))
	}

	// Персистентность погашений: состояния Spent/SpentAt переживают перезапуск.
	c.SetStatePath(filepath.Join(*batchesDir, "spent-state.json"))
	c.LoadSpentState()

	// Дисковое состояние: индекс единиц, погашения и сканы в Pebble.
	// Старые JSON/JSONL подхватываются один раз при первом старте.
	if c.Store != nil {
		if n, err := c.IndexUnits(); err != nil {
			log.Fatalf("индекс единиц: %v", err)
		} else {
			log.Printf("индекс единиц: %d (pebble: %s)", n, *dbPath)
		}
		if n, err := c.Store.ImportSpentJSON(filepath.Join(*batchesDir, "spent-state.json")); err != nil {
			log.Printf("миграция погашений: %v", err)
		} else if n > 0 {
			log.Printf("миграция погашений из spent-state.json: %d", n)
		}
		if n, err := c.Store.ImportScansJSONL(*logPath); err != nil {
			log.Printf("миграция сканов: %v", err)
		} else if n > 0 {
			log.Printf("миграция сканов из %s: %d", *logPath, n)
		}
	}

	if *brand != "" && !api.HasBrand(*brand) {
		log.Fatalf("бренд %q не найден: вшитые профили лежат в internal/api/web/brands", *brand)
	}

	srv := &api.Server{Chain: c, ScanLog: *logPath, DemoScan: *demoScan, Brand: *brand, Custody: chain.NewCustodyRegistry(filepath.Join(*batchesDir, "custody-state.json"))}
	if err := srv.SetScanProtection(*scanLimitUnit, *scanLimitIP, *scanLimitWindow, *scanKey); err != nil {
		log.Fatal(err)
	}
	if *scanKey != "" {
		log.Printf("сканы принимаются только с подписью сканера (X-Scan-Token), лимиты %d/unit и %d/ip за %s",
			*scanLimitUnit, *scanLimitIP, *scanLimitWindow)
	} else {
		log.Printf("лимиты сканов: %d на упаковку и %d на адрес за %s", *scanLimitUnit, *scanLimitIP, *scanLimitWindow)
	}
	// «Печати» партий: batch_id → чекпоинт L1 (переживает рестарт).
	srv.SetSealPath(filepath.Join(*batchesDir, "seal-state.json"))
	srv.LoadSeals()

	if *anchor {
		pass, err := os.ReadFile(*rpcPassFile)
		if err != nil {
			log.Fatalf("rpc-pass-file: %v", err)
		}
		key, err := os.ReadFile(*keyFile)
		if err != nil {
			log.Fatalf("node-key-file: %v (см. scripts/bootstrap-node.sh)", err)
		}
		client := node.NewClient(*rpcURL, *rpcUser, strings.TrimSpace(string(pass)), *signer, strings.TrimSpace(string(key)))
		anc, err := node.LoadAnchorer(client, *schemaHash, *sidechainNamespace, *sidechainName, *anchorStatePath, 8.0, 5000, *uniqueNamespace, log.Printf)
		anc.MetadataV3 = *anchorMetadata
		if err != nil {
			log.Fatal(err)
		}
		if anc.MetadataV3 {
			// Предохранитель: флаг включает v3 только если нода подтвердила
			// готовность. До сетевого апгрейда чекпоинты идут версией 1.
			if err := anc.V3Ready(); err != nil {
				log.Printf("чекпоинты v3 заблокированы нодой: %v (идём версией 1)", err)
			} else {
				log.Printf("чекпоинты v3 разрешены нодой")
			}
		}
		// регистрация может требовать подтверждений депозита (mainnet-блоки
		// по 6-10 мин) — ошибка НЕ фатальна, доводим в фоновом ретрае
		if err := anc.EnsureRegistered(); err != nil {
			log.Printf("якорение (продолжим в ретрае): %v", err)
		}
		if firstRoot != "" {
			srv.BaseRoot = firstRoot
			srv.PendingBaseline = true
		}
		srv.Anchor = anc
		// фоновый ретрай: сначала регистрация, затем чекпоинты
		go func() {
			for {
				time.Sleep(10 * time.Second)
				if !anc.Registered {
					if err := anc.EnsureRegistered(); err != nil {
						log.Printf("anchor retry (register): %v", err)
					}
					continue
				}
				if !srv.HasPendingWork() {
					continue
				}
				if txid, err := srv.FlushPending(); err != nil {
					log.Printf("anchor retry: %v", err)
				} else {
					log.Printf("чекпоинт L1 отправлен (retry): txid=%s", txid)
				}
			}
		}()
	}

	log.Printf("verification backend на %s (anchor=%v)", *addr, *anchor)
	log.Fatal(http.ListenAndServe(*addr, srv.Router()))
}
