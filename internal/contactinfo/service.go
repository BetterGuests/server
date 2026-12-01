package contactinfo

import (
	"regexp"
	"slices"
	"strings"
	"unicode"

	"golang.org/x/text/unicode/norm"
)

const (
	numberWord = `(?:zero|one|two|three|four|five|six|seven|eight|nine)`
	spelledDot = `(?:\s*[\(\[\{]\s*dot\s*[\)\]\}]\s*|\s+dot\s+)`
	spelledAt  = `(?:\s*@\s*|\s*[\(\[\{]\s*at\s*[\)\]\}]\s*)`
	linkEnding = `(?:com|net|org|io|co|app|info|biz|ly|gg|rentals|vacations)`
)

var (
	numberWordRun = regexp.MustCompile(`\b` + numberWord + `+\b`)
	singleNumber  = regexp.MustCompile(numberWord)
	digitValues   = map[string]string{
		"zero": "0", "one": "1", "two": "2", "three": "3", "four": "4",
		"five": "5", "six": "6", "seven": "7", "eight": "8", "nine": "9",
	}
	letterOAsZero = regexp.MustCompile(`(\d[\s\-.]?)(?:oh|o)([\s\-.]?\d)`)
	spokenDash    = regexp.MustCompile(`\b(?:dash|hyphen|dot)\b`)

	notPhoneNumbers = []*regexp.Regexp{
		regexp.MustCompile(`\b20\d{2}-\d{1,2}-\d{1,2}\b`),
		regexp.MustCompile(`\b(?:0?[1-9]|1[0-2])[\-./](?:0?[1-9]|[12]\d|3[01])[\-./](?:20)?\d{2}\b`),
		regexp.MustCompile(`\b(?:0?[1-9]|1[0-2])/(?:0?[1-9]|[12]\d|3[01])\b`),
		regexp.MustCompile(`\b\d{1,2}:\d{2}\b`),
		regexp.MustCompile(`\$\s?(?:\d{1,3}(?:,\d{3})+|\d{1,6})(?:\.\d{2})?\b`),
	}

	digitRun   = regexp.MustCompile(`\+?\d(?:[\s\-.()\[\]_/\\*|,~·•–—:]{0,3}\d)+`)
	localShape = regexp.MustCompile(`^[2-9]\d{2}[\s\-.]{0,3}(?:\d{2}[1-9]\d|\d{3}[1-9])$`)

	ownLink = regexp.MustCompile(`(?:https?://)?(?:www\.)?\bbetter-guests\.com(?:/[^\s]*)?`)

	contactPatterns = []*regexp.Regexp{
		regexp.MustCompile(`[a-z0-9._%+\-]+` + spelledAt + `[a-z0-9\-]+(?:\.|` + spelledDot + `)[a-z]{2,}`),
		regexp.MustCompile(`\b(?:g-?mail|yahoo|hotmail|icloud|aol|proton ?mail)\b`),
		regexp.MustCompile(`\b(?:https?://|www\.)\S+`),
		regexp.MustCompile(`\b[a-z0-9\-]+(?:\.|` + spelledDot + `)` + linkEnding + `\b`),
		regexp.MustCompile(`\b(?:wa|t|m)\.me\b`),
		regexp.MustCompile(`(?:^|[\s(:])@[a-z0-9_.]{3,}`),
		regexp.MustCompile(`\$[a-z][a-z0-9_\-]{2,}`),
	}

	offPlatformNames = regexp.MustCompile(
		`\b(?:venmo|zelle|pay ?pal|cash ?app|apple ?pay|google ?pay|western union|money ?gram|wire transfer|bitcoin|crypto|` +
			`whats ?app|telegram|instagram|(?:on|my) insta|insta:|facebook|snap ?chat|tik ?tok|we ?chat|face ?time|` +
			`air ?bnb|vrbo|furnished ?finder)\b`)

	familyName     = regexp.MustCompile(`\bzelle\b`)
	spacedLetters  = regexp.MustCompile(`\b(?:[a-z][ .\-_*]){3,}[a-z]\b`)
	letterSpacing  = regexp.MustCompile(`[ .\-_*]`)
	anyLetter      = regexp.MustCompile(`\p{L}`)
	trailingDigits = regexp.MustCompile(`\d[\d\s\-.()]*$`)
	anyDigit       = regexp.MustCompile(`\d`)
)

func Found(text string) bool {
	plain := ownLink.ReplaceAllString(normalize(text), " ")
	if hasPhoneNumber(spellDigits(plain)) {
		return true
	}
	if slices.ContainsFunc(contactPatterns, func(pattern *regexp.Regexp) bool { return pattern.MatchString(plain) }) {
		return true
	}
	return offPlatformNames.MatchString(plain) || offPlatformNames.MatchString(joinSpacedLetters(plain))
}

func FoundInName(name string) bool {
	return Found(familyName.ReplaceAllString(normalize(name), " "))
}

func FoundAcross(earlierNewestFirst []string, latest string) bool {
	if !IsNumberPiece(latest) {
		return false
	}
	joined := spellDigits(normalize(latest))
	for _, earlier := range earlierNewestFirst {
		digits := spellDigits(normalize(earlier))
		if IsNumberPiece(earlier) {
			joined = strings.TrimSpace(digits) + " " + joined
		} else {
			joined = strings.TrimSpace(trailingDigits.FindString(digits)) + " " + joined
		}
		if hasPhoneNumber(joined) {
			return true
		}
		if !IsNumberPiece(earlier) {
			break
		}
	}
	return false
}

func IsNumberPiece(text string) bool {
	digits := spellDigits(normalize(text))
	return anyDigit.MatchString(digits) && !anyLetter.MatchString(digits)
}

func LeaksWhileTyping(draft string) bool {
	if Found(draft) || IsNumberPiece(draft) || strings.Contains(draft, "@") {
		return true
	}
	return slices.ContainsFunc(phoneCandidates(spellDigits(normalize(draft))), func(run string) bool {
		return countDigits(run) >= draftDigits
	})
}

func normalize(text string) string {
	visible := strings.Map(func(character rune) rune {
		if unicode.In(character, unicode.Cf, unicode.Mn, unicode.Me) {
			return -1
		}
		return character
	}, norm.NFKC.String(text))
	return strings.ToLower(visible)
}

func spellDigits(text string) string {
	text = numberWordRun.ReplaceAllStringFunc(text, func(run string) string {
		return singleNumber.ReplaceAllStringFunc(run, func(word string) string { return digitValues[word] })
	})
	for previous := ""; previous != text; {
		previous = text
		text = letterOAsZero.ReplaceAllString(text, "${1}0${2}")
	}
	return spokenDash.ReplaceAllString(text, "-")
}

func phoneCandidates(text string) []string {
	for _, pattern := range notPhoneNumbers {
		text = pattern.ReplaceAllString(text, " # ")
	}
	return digitRun.FindAllString(text, -1)
}

func hasPhoneNumber(text string) bool {
	return slices.ContainsFunc(phoneCandidates(text), func(run string) bool {
		digits := countDigits(run)
		switch {
		case digits >= phoneDigits:
			return true
		case strings.HasPrefix(run, "+"):
			return digits >= internationalDigits
		default:
			return digits == localPhoneDigits && localShape.MatchString(run)
		}
	})
}

func countDigits(text string) int {
	return len(anyDigit.FindAllString(text, -1))
}

func joinSpacedLetters(text string) string {
	return spacedLetters.ReplaceAllStringFunc(text, func(spaced string) string {
		return letterSpacing.ReplaceAllString(spaced, "")
	})
}
