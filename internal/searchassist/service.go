package searchassist

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/anthropics/anthropic-sdk-go/v2"
	"github.com/anthropics/anthropic-sdk-go/v2/option"

	"github.com/BetterGuests/BetterGuests-Server/internal/listings"
)

var (
	stayTypes       = []string{"any", "room", "house", "unique"}
	flexibleLengths = []string{"", "weekend", "week", "month"}
	propertyTypes   = []string{"", "house", "apartment", "condo", "townhouse", "villa", "cabin", "cottage"}
)

type SearchAssistService struct {
	client anthropic.Client
	now    func() time.Time
}

func ConfigFromLookup(lookup func(string) string) (Config, bool) {
	config := Config{
		APIKey:      strings.TrimSpace(lookup("ANTHROPIC_API_KEY")),
		WorkspaceID: strings.TrimSpace(lookup("ANTHROPIC_WORKSPACE_ID")),
	}
	switchedOn := strings.TrimSpace(lookup(toggleVariable)) == "true"
	return config, switchedOn && config.APIKey != ""
}

func NewSearchAssistService(config Config, options ...option.RequestOption) *SearchAssistService {
	defaults := []option.RequestOption{option.WithAPIKey(config.APIKey), option.WithMaxRetries(searchRetries)}
	if config.WorkspaceID != "" {
		defaults = append(defaults, option.WithHeader(workspaceHeader, config.WorkspaceID))
	}
	return &SearchAssistService{
		client: anthropic.NewClient(append(defaults, options...)...),
		now:    time.Now,
	}
}

func (service *SearchAssistService) Interpret(ctx context.Context, query Query) (Interpretation, error) {
	text := strings.TrimSpace(query.Text)
	if text == "" || utf8.RuneCountInString(text) > maxQueryRunes {
		return Interpretation{}, ErrInvalidQuery
	}
	today := service.guestDate(query.Today)
	params, err := searchRequest(text, today)
	if err != nil {
		return Interpretation{}, err
	}
	ctx, cancel := context.WithTimeout(ctx, searchDeadline)
	defer cancel()
	message, err := service.client.Beta.Messages.New(ctx, params)
	if err != nil {
		return Interpretation{}, fmt.Errorf("%w: %w", ErrAssistantFails, err)
	}
	if message.StopReason != anthropic.BetaStopReasonEndTurn {
		return Interpretation{}, fmt.Errorf("%w: stopped early (%s)", ErrNotUnderstood, message.StopReason)
	}
	for _, block := range message.Content {
		if answer, ok := block.AsAny().(anthropic.BetaTextBlock); ok {
			return interpretationFrom(answer.Text, today)
		}
	}
	return Interpretation{}, ErrNotUnderstood
}

func (service *SearchAssistService) guestDate(claimed string) time.Time {
	serverToday := service.now().UTC().Truncate(24 * time.Hour)
	date, err := time.Parse(time.DateOnly, claimed)
	if err != nil || date.Sub(serverToday).Abs() > maxClockSkewDays*24*time.Hour {
		return serverToday
	}
	return date
}

func searchRequest(text string, today time.Time) (anthropic.BetaMessageNewParams, error) {
	encoded, err := json.Marshal(searchInput{
		Today:   today.Format(time.DateOnly),
		Weekday: today.Weekday().String(),
		Request: text,
	})
	if err != nil {
		return anthropic.BetaMessageNewParams{}, fmt.Errorf("encode search: %w", err)
	}
	return anthropic.BetaMessageNewParams{
		Model:     searchModel,
		MaxTokens: maxSearchTokens,
		System:    []anthropic.BetaTextBlockParam{{Text: searchInstructions}},
		OutputConfig: anthropic.BetaOutputConfigParam{
			Effort: anthropic.BetaOutputConfigEffortLow,
			Format: anthropic.BetaJSONOutputFormatParam{Schema: interpretationSchema()},
		},
		Fallbacks: anthropic.BetaFallbacksParamOfDefault(),
		Betas:     []anthropic.AnthropicBeta{anthropic.AnthropicBetaServerSideFallback2026_07_01},
		Messages: []anthropic.BetaMessageParam{anthropic.NewBetaUserMessage(
			anthropic.NewBetaTextBlock(string(encoded)),
		)},
	}, nil
}

func searchableAmenities() []string {
	names := make([]string, 0, len(listings.CurrentAmenities)+1)
	for _, amenity := range listings.CurrentAmenities {
		names = append(names, string(amenity))
	}
	return append(names, petsAmenity)
}

func interpretationSchema() map[string]any {
	text := map[string]any{"type": "string"}
	number := map[string]any{"type": "integer"}
	listOf := func(items map[string]any) map[string]any {
		return map[string]any{"type": "array", "items": items}
	}
	oneOf := func(values []string) map[string]any {
		return map[string]any{"type": "string", "enum": values}
	}
	properties := map[string]any{
		"place":           text,
		"check_in":        text,
		"check_out":       text,
		"flexible_length": oneOf(flexibleLengths),
		"flexible_months": listOf(number),
		"adults":          number,
		"children":        number,
		"infants":         number,
		"pets":            number,
		"min_nightly_usd": number,
		"max_nightly_usd": number,
		"stay_type":       oneOf(stayTypes),
		"property_type":   oneOf(propertyTypes),
		"amenities":       listOf(oneOf(searchableAmenities())),
		"unmatched":       listOf(text),
	}
	required := make([]string, 0, len(properties))
	for name := range properties {
		required = append(required, name)
	}
	slices.Sort(required)
	return map[string]any{
		"type":                 "object",
		"properties":           properties,
		"required":             required,
		"additionalProperties": false,
	}
}

func interpretationFrom(text string, today time.Time) (Interpretation, error) {
	var answer Interpretation
	if err := json.Unmarshal([]byte(text), &answer); err != nil {
		return Interpretation{}, fmt.Errorf("%w: decode: %w", ErrNotUnderstood, err)
	}
	answer.Place = shortened(answer.Place, maxPlaceRunes)
	answer.CheckIn, answer.CheckOut = bookableDates(answer.CheckIn, answer.CheckOut, today)
	if !slices.Contains(flexibleLengths, answer.FlexibleLength) || answer.CheckIn != "" {
		answer.FlexibleLength = ""
	}
	answer.FlexibleMonths = calendarMonths(answer.FlexibleMonths, answer.CheckIn != "")
	answer.Adults = clamped(answer.Adults, maxGuests)
	answer.Children = clamped(answer.Children, maxGuests)
	answer.Infants = clamped(answer.Infants, maxPartyExtras)
	answer.Pets = clamped(answer.Pets, maxPartyExtras)
	answer.MinNightlyUSD = clamped(answer.MinNightlyUSD, maxNightlyUSD)
	answer.MaxNightlyUSD = clamped(answer.MaxNightlyUSD, maxNightlyUSD)
	if answer.MaxNightlyUSD > 0 && answer.MinNightlyUSD > answer.MaxNightlyUSD {
		answer.MinNightlyUSD = 0
	}
	if !slices.Contains(stayTypes, answer.StayType) {
		answer.StayType = "any"
	}
	if !slices.Contains(propertyTypes, answer.PropertyType) {
		answer.PropertyType = ""
	}
	answer.Amenities = knownAmenities(answer.Amenities)
	answer.Unmatched = shortWishes(answer.Unmatched)
	if foundNothing(answer) {
		return Interpretation{}, ErrNotUnderstood
	}
	return answer, nil
}

func foundNothing(answer Interpretation) bool {
	return answer.Place == "" && answer.CheckIn == "" && answer.FlexibleLength == "" &&
		len(answer.FlexibleMonths) == 0 &&
		answer.Adults+answer.Children+answer.Infants+answer.Pets == 0 &&
		answer.MinNightlyUSD == 0 && answer.MaxNightlyUSD == 0 &&
		answer.StayType == "any" && answer.PropertyType == "" && len(answer.Amenities) == 0
}

func bookableDates(checkIn, checkOut string, today time.Time) (string, string) {
	start, err := time.Parse(time.DateOnly, checkIn)
	if err != nil || start.Before(today) || start.After(today.AddDate(0, 0, maxDaysAhead)) {
		return "", ""
	}
	end, err := time.Parse(time.DateOnly, checkOut)
	if err != nil || !end.After(start) || end.After(start.AddDate(0, 0, maxStayNights)) {
		return checkIn, ""
	}
	return checkIn, checkOut
}

func calendarMonths(months []int, hasDates bool) []int {
	kept := []int{}
	for _, month := range months {
		if !hasDates && month >= 1 && month <= 12 && !slices.Contains(kept, month) {
			kept = append(kept, month)
		}
	}
	return kept
}

func knownAmenities(amenities []string) []string {
	known := searchableAmenities()
	kept := []string{}
	for _, amenity := range amenities {
		if slices.Contains(known, amenity) && !slices.Contains(kept, amenity) {
			kept = append(kept, amenity)
		}
	}
	return kept
}

func shortWishes(wishes []string) []string {
	kept := []string{}
	for _, wish := range wishes {
		if wish = shortened(wish, maxPlaceRunes); wish != "" && len(kept) < maxUnmatched {
			kept = append(kept, wish)
		}
	}
	return kept
}

func shortened(text string, limit int) string {
	text = strings.TrimSpace(text)
	if utf8.RuneCountInString(text) <= limit {
		return text
	}
	return strings.TrimSpace(string([]rune(text)[:limit]))
}

func clamped(value, highest int) int {
	return min(max(value, 0), highest)
}
