// finance — финансовый контур GeoCoin Parts (демо-MVP для B2B-презентации):
// эскроу Delivery-vs-Payment, рассрочка с траншами по подтверждённому
// выбытию, ретро-бонусы по геозонам. Состояния партий берутся из учётного
// контура (verification backend) или из демо-источника (-demo).
//
// Использование:
//
//	go run ./cmd/finance -backend http://127.0.0.1:8087 -addr :8091
//	go run ./cmd/finance -demo -addr :8091      # стенд без backend'а
//
// Панель: http://127.0.0.1:8091/  API: /api/finance/state
// См. docs/FINANCE_MVP_RU.md.
package main

import (
	"flag"
	"log"
	"net/http"
	"time"

	"geocoin.parts/finance/internal/finance"
)

func main() {
	addr := flag.String("addr", ":8091", "адрес HTTP")
	dataDir := flag.String("data", "finance-data", "каталог состояния контура (журнал, договоры, отчёты)")
	backend := flag.String("backend", "http://127.0.0.1:8087", "URL verification backend (учётный контур); пусто — только демо-источник")
	pollSec := flag.Int("poll", 5, "период сверки с учётным контуром, секунд")
	demo := flag.Bool("demo", false, "демо-режим: синтетический источник и кнопки симуляции в панели")
	flag.Parse()

	if *demo {
		*backend = ""
	}

	var src finance.Source
	var demoSrc *finance.DemoSource
	sourceName := *backend
	if *backend != "" {
		src = finance.NewBackendSource(*backend)
		log.Printf("учётный контур: %s (сверка каждые %d с)", *backend, *pollSec)
	} else {
		demoSrc = finance.NewDemoSource()
		src = demoSrc
		sourceName = "demo-source (синтетическая партия DEMO-LOT-0001)"
		log.Printf("демо-источник: %s", sourceName)
	}

	store := finance.NewContractStore(*dataDir + "/contracts.json")
	led := finance.NewLedger(*dataDir + "/ledger.json")
	eng := finance.NewEngine(store, led, src, demoSrc, *dataDir+"/reports")
	srv := &finance.Server{Eng: eng, Demo: *demo, Source: sourceName}

	go func() {
		for {
			time.Sleep(time.Duration(*pollSec) * time.Second)
			eng.ReconcileAll()
		}
	}()

	// маршрутизация: /assets — статика панели, остальное — Router()
	mux := http.NewServeMux()
	mux.Handle("/assets/", srv.AssetsHandler())
	mux.Handle("/", srv.Router())

	log.Printf("финансовый контур на %s (панель: http://127.0.0.1%s/)", *addr, *addr)
	log.Fatal(http.ListenAndServe(*addr, mux))
}
