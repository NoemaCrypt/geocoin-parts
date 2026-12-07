// Package risk — счётчик сканов и гео-скор (Фаза 0, mock).
//
// Правила пилота:
//   - счётчик уникальных проверок за 24 ч (сканы дилера с авторизацией
//     помечаются source="dealer" и не завышают риск);
//   - гео-скор: дистанция/Δt между последовательными сканами > ~900 км/ч
//     (MVP — ортодромия на сфере; на проде GeographicLib WGS84 из L1-репо);
//   - выход: risk_score 0–100 + человекочитаемые флаги.
package risk

import (
	"fmt"
	"math"
	"sort"

	"geocoin.parts/backend/internal/chain"
)

const (
	// MaxCivilSpeed км/ч — порог impossible travel (самолёт + запас).
	MaxCivilSpeed = 900.0
	// YellowScans24h — порог жёлтого баннера.
	YellowScans24h = 10
	// RedScans24h — порог красного («клонированная этикетка»).
	RedScans24h = 45
)

// Evaluate считает риск по истории сканов одного unit_id.
// zone — допустимый регион текущего custodian (nil = custody не известна):
// скан за пределами радиуса — custody_mismatch («серый импорт»), совмещённый
// с гео-скоростью/аномальным счётчиком — custody_critical (красный +
// рекомендация freeze).
func Evaluate(recs []chain.ScanRecord, now int64, zone *chain.DealerZone) (score int, flags []string) {
	sort.Slice(recs, func(i, j int) bool { return recs[i].TS < recs[j].TS })

	// 1. счётчик за 24 ч (уникальные пары lat/lon; dealer-сканы не считаем)
	dayAgo := now - 24*3600
	seen := make(map[string]bool)
	scans24 := 0
	for _, r := range recs {
		if r.TS < dayAgo || r.Source == "dealer" {
			continue
		}
		key := coordKey(r.Lat, r.Lon)
		if !seen[key] {
			seen[key] = true
			scans24++
		}
	}
	switch {
	case scans24 > RedScans24h:
		score += 50
		flags = append(flags, "scan_count_red")
	case scans24 > YellowScans24h:
		score += 20
		flags = append(flags, "scan_count_yellow")
	}

	// 2. гео-скор по последовательным сканам
	geoVelocity := false
	for i := 1; i < len(recs); i++ {
		a, b := recs[i-1], recs[i]
		dt := b.TS - a.TS
		if dt <= 0 {
			continue
		}
		d := DistanceKm(a.Lat, a.Lon, b.Lat, b.Lon)
		speed := d / (float64(dt) / 3600.0)
		if speed > MaxCivilSpeed && d > 50 { // >50 км отсекает шум GPS-дрейфа
			score += 50
			flags = append(flags, "geo_velocity")
			geoVelocity = true
			break
		}
	}

	// 3. custody-mismatch: скан вне допустимого региона текущего custodian
	custodyMismatch := false
	if zone != nil && zone.RadiusKm > 0 {
		for _, r := range recs {
			if r.Source == "dealer" { // сканы дилера со своим складом не проверяем
				continue
			}
			if DistanceKm(r.Lat, r.Lon, zone.Lat, zone.Lon) > zone.RadiusKm {
				custodyMismatch = true
				break
			}
		}
	}
	switch {
	case custodyMismatch && (geoVelocity || scans24 > RedScans24h):
		score += 60
		flags = append(flags, "custody_critical")
	case custodyMismatch:
		score += 30
		flags = append(flags, "custody_mismatch")
	}

	if score > 100 {
		score = 100
	}
	if score == 0 {
		flags = []string{}
	}
	return score, flags
}

// DistanceKm — геодезическое расстояние по эллипсоиду WGS84 (обратная задача
// Vincenty), в километрах. Ортодромия по сфере ошибалась до 0,5% (для Москва —
// Мадрид это ~13 км), из-за чего геозоны и geo-velocity срабатывали на границе;
// на эллипсоиде расхождение с GeographicLib — миллиметры.
// Для почти антиподальных точек (рядом с сингулярностью итерации) откатываемся
// на сферическую ортодромию: там ошибка эллипсоида пренебрежимо мала для риска.
func DistanceKm(lat1, lon1, lat2, lon2 float64) float64 {
	const (
		a = 6378137.0         // большая полуось WGS84, м
		f = 1 / 298.257223563 // сжатие WGS84
		b = a * (1 - f)       // малая полуось
	)
	if lat1 == lat2 && lon1 == lon2 {
		return 0
	}
	L := rad(normLon(lon2 - lon1))
	U1 := math.Atan((1 - f) * math.Tan(rad(lat1)))
	U2 := math.Atan((1 - f) * math.Tan(rad(lat2)))
	sinU1, cosU1 := math.Sin(U1), math.Cos(U1)
	sinU2, cosU2 := math.Sin(U2), math.Cos(U2)

	lambda := L
	var sinSigma, cosSigma, sigma, cos2Alpha, cos2SigmaM, sinLambda, cosLambda float64
	for i := 0; i < 200; i++ {
		sinLambda, cosLambda = math.Sin(lambda), math.Cos(lambda)
		sinSigma = math.Hypot(cosU2*sinLambda, cosU1*sinU2-sinU1*cosU2*cosLambda)
		if sinSigma == 0 {
			return 0 // совпадающие точки
		}
		cosSigma = sinU1*sinU2 + cosU1*cosU2*cosLambda
		sigma = math.Atan2(sinSigma, cosSigma)
		sinAlpha := cosU1 * cosU2 * sinLambda / sinSigma
		cos2Alpha = 1 - sinAlpha*sinAlpha
		if cos2Alpha != 0 {
			cos2SigmaM = cosSigma - 2*sinU1*sinU2/cos2Alpha
		} else {
			cos2SigmaM = 0 // экваториальная линия
		}
		C := f / 16 * cos2Alpha * (4 + f*(4-3*cos2Alpha))
		prev := lambda
		lambda = L + (1-C)*f*sinAlpha*(sigma+C*sinSigma*(cos2SigmaM+C*cosSigma*(-1+2*cos2SigmaM*cos2SigmaM)))
		if math.Abs(lambda-prev) < 1e-12 {
			break
		}
		if i == 199 {
			return GreatCircleKm(lat1, lon1, lat2, lon2) // не сошлось — сфера
		}
	}

	u2 := cos2Alpha * (a*a - b*b) / (b * b)
	A := 1 + u2/16384*(4096+u2*(-768+u2*(320-175*u2)))
	B := u2 / 1024 * (256 + u2*(-128+u2*(74-47*u2)))
	dSigma := B * sinSigma * (cos2SigmaM + B/4*(cosSigma*(-1+2*cos2SigmaM*cos2SigmaM)-
		B/6*cos2SigmaM*(-3+4*sinSigma*sinSigma)*(-3+4*cos2SigmaM*cos2SigmaM)))
	return b * A * (sigma - dSigma) / 1000
}

// normLon — приводит разность долгот к диапазону (-180, 180].
func normLon(d float64) float64 {
	for d > 180 {
		d -= 360
	}
	for d <= -180 {
		d += 360
	}
	return d
}

// GreatCircleKm — сферическая ортодромия: запасной путь для случаев, где
// Vincenty не сходится (почти антиподальные точки) и для грубых оценок.
func GreatCircleKm(lat1, lon1, lat2, lon2 float64) float64 {
	const r = 6371.0088 // средний радиус WGS84
	p1, p2 := rad(lat1), rad(lat2)
	dp := p2 - p1
	dl := rad(lon2 - lon1)
	h := math.Sin(dp/2)*math.Sin(dp/2) + math.Cos(p1)*math.Cos(p2)*math.Sin(dl/2)*math.Sin(dl/2)
	return 2 * r * math.Asin(math.Min(1, math.Sqrt(h)))
}

func rad(d float64) float64 { return d * math.Pi / 180 }

func coordKey(lat, lon float64) string {
	// грубая ячейка ~1 км: сканы из одной точки не дублируют счётчик
	return fmt.Sprintf("%d:%d", int(lat*90), int(lon*90))
}
