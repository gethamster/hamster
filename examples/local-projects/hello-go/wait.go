// Package wait formats a wait time for people. go-cmp is the one dependency,
// used by the tests.
package wait

import (
	"errors"
	"fmt"
	"math"
	"time"
)

// Describe formats a non-negative wait.
func Describe(seconds float64) (string, error) {
	if math.IsNaN(seconds) || math.IsInf(seconds, 0) || seconds < 0 {
		return "", errors.New("wait must be a finite, non-negative number of seconds")
	}
	return fmt.Sprintf("ready in %s", time.Duration(seconds*float64(time.Second)).Round(time.Second)), nil
}
