package identity

import (
	"context"
	"slices"
	"strings"
	"unicode"

	"golang.org/x/text/runes"
	"golang.org/x/text/transform"
	"golang.org/x/text/unicode/norm"
)

type NameParts struct {
	First  string
	Middle string
	Last   string
	Suffix string
}

type AccountName struct {
	First string
	Last  string
}

func (name AccountName) Known() bool {
	return len(nameTokens(name.First)) > 0 && len(nameTokens(name.Last)) > 0
}

func (name NameParts) Known() bool {
	return len(nameTokens(name.First)) > 0 && len(nameTokens(name.Last)) > 0
}

var accentStripper = transform.Chain(norm.NFD, runes.Remove(runes.In(unicode.Mn)), norm.NFC)

func nameTokens(value string) []string {
	stripped, _, err := transform.String(accentStripper, value)
	if err != nil {
		stripped = value
	}
	fields := strings.FieldsFunc(strings.ToUpper(stripped), func(r rune) bool {
		return !unicode.IsLetter(r) && !unicode.IsDigit(r)
	})
	return fields
}

func containsAll(have, want []string) bool {
	for _, token := range want {
		found := false
		for _, candidate := range have {
			if candidate == token {
				found = true
				break
			}
		}
		if !found {
			return false
		}
	}
	return true
}

func NamesMatch(document NameParts, typed AccountName) bool {
	if !document.Known() || !typed.Known() {
		return false
	}
	typedFirst, typedLast := nameTokens(typed.First), nameTokens(typed.Last)
	documentFirst := append(nameTokens(document.First), nameTokens(document.Middle)...)
	documentLast := nameTokens(document.Last)
	return containsAll(documentLast, typedLast) && containsAll(documentFirst, typedFirst[:1]) ||
		containsAll(typedLast, documentLast) && containsAll(documentFirst, typedFirst[:1])
}

type accountNameKey struct{}

func WithAccountName(ctx context.Context, name AccountName) context.Context {
	return context.WithValue(ctx, accountNameKey{}, name)
}

func accountNameFrom(ctx context.Context) AccountName {
	name, _ := ctx.Value(accountNameKey{}).(AccountName)
	return name
}

func (outcome Outcome) withNameCheck(kind DocumentType, license LicenseFacts, passport PassportFacts, typed AccountName) Outcome {
	var document NameParts
	switch {
	case (kind == DriversLicense || kind == StateID) && license.Read:
		document = license.Name
	case kind == Passport && passport.Read:
		document = NameParts{First: passport.MRZ.GivenNames, Last: passport.MRZ.Surname}
	default:
		return outcome
	}
	switch {
	case !typed.Known():
		outcome.Reasons = appendReason(outcome.Reasons, ReasonNameMissing)
		outcome.Signals["name_matches"] = false
	case !NamesMatch(document, typed):
		outcome.Reasons = appendReason(outcome.Reasons, ReasonNameMismatch)
		outcome.Signals["name_matches"] = false
	default:
		outcome.Signals["name_matches"] = true
	}
	return outcome
}

func appendReason(reasons []ReviewReason, reason ReviewReason) []ReviewReason {
	if slices.Contains(reasons, reason) {
		return reasons
	}
	return append(reasons, reason)
}

func (outcome Outcome) CleanMatch() bool {
	matched, _ := outcome.Signals["name_matches"].(bool)
	return matched && outcome.Assurance == AssuranceFormatValidated && len(outcome.Reasons) == 0 && outcome.Face == nil
}
