package listings

import (
	"strconv"
	"strings"
)

type HouseRuleOption struct {
	Key      string     `json:"key"`
	Label    string     `json:"label"`
	Template string     `json:"template"`
	Choices  [][]string `json:"choices"`
	Defaults []string   `json:"defaults"`
}

var houseRuleOptions = []HouseRuleOption{
	{
		Key: "quiet_hours", Label: "Quiet hours", Template: "Quiet hours: {0} to {1}",
		Choices: [][]string{
			{"9:00 PM", "9:30 PM", "10:00 PM", "10:30 PM", "11:00 PM", "11:30 PM", "12:00 AM"},
			{"6:00 AM", "6:30 AM", "7:00 AM", "7:30 AM", "8:00 AM", "8:30 AM", "9:00 AM"},
		},
		Defaults: []string{"10:00 PM", "8:00 AM"},
	},
	fixedRule("pets", "Allow pets", "Pets allowed"),
	{
		Key: "smoking", Label: "No smoking", Template: "No smoking {0}",
		Choices:  [][]string{{"indoors", "anywhere on the property"}},
		Defaults: []string{"indoors"},
	},
	fixedRule("parties", "No parties or events", "No parties or events"),
	fixedRule("overnight_guests", "No unregistered overnight guests", "No unregistered overnight guests"),
	{
		Key: "visitors", Label: "Limit daytime visitors", Template: "Daytime visitors: up to {0}",
		Choices:  [][]string{{"2", "3", "4", "5", "6", "8", "10"}},
		Defaults: []string{"4"},
	},
	{
		Key: "parking", Label: "Limit parking", Template: "Parking: up to {0}",
		Choices:  [][]string{{"1 car", "2 cars", "3 cars", "4 cars", "5 cars", "6 cars"}},
		Defaults: []string{"2 cars"},
	},
	fixedRule("shoes", "No shoes indoors", "No shoes indoors"),
	fixedRule("flames", "No candles or open flames", "No candles or open flames"),
	fixedRule("fireworks", "No fireworks", "No fireworks"),
	fixedRule("filming", "No commercial photo or video shoots", "No commercial photo or video shoots"),
	fixedRule("lock_up", "Lock up when leaving", "Lock doors and windows when you leave"),
}

var ruleKeysByTitle = indexRuleTitles(houseRuleOptions)

func fixedRule(key, label, title string) HouseRuleOption {
	return HouseRuleOption{Key: key, Label: label, Template: title, Choices: [][]string{}, Defaults: []string{}}
}

func indexRuleTitles(options []HouseRuleOption) map[string]string {
	keys := map[string]string{}
	for _, option := range options {
		titles := []string{option.Template}
		for slot, choices := range option.Choices {
			titles = fillSlot(titles, "{"+strconv.Itoa(slot)+"}", choices)
		}
		for _, title := range titles {
			keys[title] = option.Key
		}
	}
	return keys
}

func fillSlot(titles []string, slot string, choices []string) []string {
	filled := make([]string, 0, len(titles)*len(choices))
	for _, title := range titles {
		for _, choice := range choices {
			filled = append(filled, strings.Replace(title, slot, choice, 1))
		}
	}
	return filled
}

func validateRules(rules []HouseRule) error {
	picked := map[string]bool{}
	for index := range rules {
		rules[index].Title = strings.TrimSpace(rules[index].Title)
		key, listed := ruleKeysByTitle[rules[index].Title]
		if !listed || rules[index].Description != "" {
			return invalidListing("pick house rules from the list")
		}
		if picked[key] {
			return invalidListing("each house rule can be picked once")
		}
		picked[key] = true
	}
	return nil
}
