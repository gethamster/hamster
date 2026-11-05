package wait

import (
	"math"
	"testing"

	"github.com/google/go-cmp/cmp"
)

func TestDescribe(t *testing.T) {
	got := []string{}
	for _, seconds := range []float64{1, 90} {
		text, err := Describe(seconds)
		if err != nil {
			t.Fatal(err)
		}
		got = append(got, text)
	}
	if diff := cmp.Diff([]string{"ready in 1s", "ready in 1m30s"}, got); diff != "" {
		t.Errorf("Describe (-want +got):\n%s", diff)
	}
}

func TestRefusesInvalidWaits(t *testing.T) {
	for _, seconds := range []float64{-1, math.NaN(), math.Inf(1)} {
		if _, err := Describe(seconds); err == nil {
			t.Errorf("Describe(%v) succeeded", seconds)
		}
	}
}
