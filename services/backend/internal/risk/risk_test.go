package risk

import (
	"math"
	"testing"
)

// Эталоны посчитаны GeographicLib (WGS84, обратная геодезическая задача).
func TestDistanceKmMatchesWGS84(t *testing.T) {
	cases := []struct {
		name                   string
		lat1, lon1, lat2, lon2 float64
		want                   float64
		tolerance              float64
	}{
		{"Мадрид → Барселона", 40.4168, -3.7038, 41.3874, 2.1686, 506.300, 0.01},
		{"1° долготы на экваторе", 0, 0, 0, 1, 111.319, 0.01},
		{"1° широты на экваторе", 0, 0, 1, 0, 110.574, 0.01},
		{"Париж → Лондон", 48.8566, 2.3522, 51.5074, -0.1278, 343.923, 0.01},
		{"Минск → Мадрид", 53.9006, 27.5590, 40.4168, -3.7038, 2770.391, 0.05},
	}
	for _, c := range cases {
		got := DistanceKm(c.lat1, c.lon1, c.lat2, c.lon2)
		if math.Abs(got-c.want) > c.tolerance {
			t.Errorf("%s: DistanceKm = %.3f км, ожидалось %.3f ± %.2f", c.name, got, c.want, c.tolerance)
		}
	}
}

func TestDistanceKmSymmetryAndZero(t *testing.T) {
	a, b := DistanceKm(40.4168, -3.7038, 41.3874, 2.1686), DistanceKm(41.3874, 2.1686, 40.4168, -3.7038)
	if math.Abs(a-b) > 1e-6 {
		t.Fatalf("расстояние несимметрично: %.6f vs %.6f", a, b)
	}
	if d := DistanceKm(40.4168, -3.7038, 40.4168, -3.7038); d != 0 {
		t.Fatalf("расстояние до самой себя = %v, ожидалось 0", d)
	}
}

func TestDistanceKmAcrossDateLine(t *testing.T) {
	// 179°E → 179°W на экваторе: это 2° долготы, а не 358°.
	got := DistanceKm(0, 179, 0, -179)
	if math.Abs(got-222.639) > 0.05 {
		t.Fatalf("через линию перемены дат: %.3f км, ожидалось ~222.639", got)
	}
}

func TestDistanceKmAntipodalFallsBackToSphere(t *testing.T) {
	// Ровно антиподальные точки: Vincenty не сходится, откат на сферу,
	// где эталон — половина большой окружности (~20015 км).
	got := DistanceKm(0, 0, 0, 180)
	if got < 20000 || got > 20040 {
		t.Fatalf("антиподы: %.1f км, ожидалось ~20004–20040", got)
	}
}
