package dbtest

import (
	"strings"

	"github.com/google/uuid"
)

var digitsToLetters = strings.NewReplacer(
	"0", "g", "1", "h", "2", "i", "3", "j", "4", "k",
	"5", "l", "6", "m", "7", "n", "8", "o", "9", "p",
)

func UniqueStreetCode() string {
	return digitsToLetters.Replace(uuid.NewString())
}
