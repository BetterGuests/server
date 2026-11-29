package identity

import "strings"

// OCR on passport MRZ lines makes predictable mistakes: runs of the '<'
// filler come back as C, K, 6 or Q, or get shortened, and O/0, I/1, S/5, B/8
// swap. The TD3 layout fixes which positions are digits and which are
// letters, so repairMRZ puts each character back into the class its position
// requires. Check digits then decide whether the repair was right: a wrong
// repair fails its check and the session goes to a person with
// mrz_check_failed. It can never cause a pass on its own.
//
// Names (line 1 after the issuing state) aren't used or stored, so line 1 is
// only repaired as far as the issuing state; the rest is filler.

const (
	td3Length       = 44
	line2KnownHead  = 28 // document number .. expiry check digit
	personalNumbers = 14 // positions 28-41
)

var (
	toDigit  = strings.NewReplacer("O", "0", "Q", "0", "D", "0", "U", "0", "I", "1", "L", "1", "Z", "2", "S", "5", "B", "8", "G", "6")
	toLetter = strings.NewReplacer("0", "O", "1", "I", "2", "Z", "5", "S", "8", "B", "6", "G")
)

func keepMRZ(line string) string {
	var out strings.Builder
	for _, char := range strings.ToUpper(line) {
		if (char >= 'A' && char <= 'Z') || (char >= '0' && char <= '9') || char == '<' {
			out.WriteRune(char)
		}
	}
	return out.String()
}

func digitsAt(line []byte, positions ...int) {
	for _, position := range positions {
		line[position] = toDigit.Replace(string(line[position]))[0]
	}
}

func lettersAt(line []byte, positions ...int) {
	for _, position := range positions {
		line[position] = toLetter.Replace(string(line[position]))[0]
	}
}

// repairMRZ finds the two MRZ lines in OCR output and returns them repaired,
// or the input unchanged if there's nothing usable (ParseTD3 then refuses it).
func repairMRZ(text string) string {
	var lines []string
	for _, line := range strings.Split(strings.ReplaceAll(text, "\r", ""), "\n") {
		if cleaned := keepMRZ(line); cleaned != "" {
			lines = append(lines, cleaned)
		}
	}
	// Line 2 is the last long line; line 1 is the one just above it. Line 1
	// only has to carry "P" and the issuing state, so it may come back short.
	index := -1
	for i := len(lines) - 1; i > 0; i-- {
		if len(lines[i]) >= line2KnownHead+2 {
			index = i
			break
		}
	}
	if index < 1 {
		return text
	}
	first, second := lines[index-1], lines[index]
	if len(first) < 5 || first[0] != 'P' {
		return text
	}

	line1 := []byte(strings.Repeat("<", td3Length))
	copy(line1, first[:min(len(first), 5)])
	line1[1] = '<'
	lettersAt(line1, 2, 3, 4)

	line2 := []byte(strings.Repeat("<", td3Length))
	if len(second) >= td3Length {
		copy(line2, second[:td3Length])
	} else {
		// The filler run in the personal-number field was shortened: keep the
		// fixed head, assume an empty personal number, and take the last two
		// characters as its check digit and the composite check digit.
		copy(line2, second[:line2KnownHead])
		line2[td3Length-2] = second[len(second)-2]
		line2[td3Length-1] = second[len(second)-1]
		if strings.Trim(second[line2KnownHead:len(second)-2], "<CKQ6") == "" {
			line2[td3Length-2] = '<'
		}
	}
	digitsAt(line2, 9, 13, 14, 15, 16, 17, 18, 19, 21, 22, 23, 24, 25, 26, 27, 43)
	lettersAt(line2, 10, 11, 12)
	if line2[42] != '<' {
		digitsAt(line2, 42)
	}
	if line2[20] == '0' {
		line2[20] = '<' // unspecified sex is '<'; never a digit
	}
	return string(line1) + "\n" + string(line2)
}
