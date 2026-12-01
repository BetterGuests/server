package contactinfo

import "testing"

func TestFound(t *testing.T) {
	tests := []struct {
		text string
		want bool
	}{
		{"Call me at 865-555-1234", true},
		{"(865) 555 1234", true},
		{"8655551234", true},
		{"+44 20 7946 0958", true},
		{"555-1234", true},
		{"8 6 5 5 5 5 1 2 3 4", true},
		{"eight six five five five five one two three four", true},
		{"eightsixfive five five five 1234", true},
		{"865 five five five one two three four", true},
		{"865-555-o123", true},
		{"865 dash 555 dash 1234", true},
		{"８６５５５５１２３４", true},
		{"865​555​1234", true},
		{"8️⃣6️⃣5️⃣5️⃣5️⃣5️⃣1️⃣2️⃣3️⃣4️⃣", true},
		{"email me jane.doe@example.com", true},
		{"jane (at) example (dot) com", true},
		{"jane at gmail", true},
		{"book direct at www.mycabin.com", true},
		{"mycabin dot com", true},
		{"see smokyrentals.net", true},
		{"wa.me/8655551", true},
		{"Venmo me instead", true},
		{"v e n m o", true},
		{"send it to $janedoe", true},
		{"find me @smoky.cabins", true},
		{"add me on WhatsApp", true},
		{"I'm also on Airbnb", true},
		{"cheaper over Zelle", true},
		{"Check-in is 4:00 PM and checkout is 11:00 AM", false},
		{"We're free 2026-11-30 to 2026-12-04", false},
		{"Dates 11/30/2026 - 12/04/2026 work", false},
		{"11/30 - 12/04 works", false},
		{"The door code is 4821#", false},
		{"Parking is for 2 cars, 3 beds and 2 baths", false},
		{"It is 1234 Maple Street, Knoxville 37922", false},
		{"The total is $1,250.00 for 4 nights", false},
		{"The cabin is 800-1000 square feet", false},
		{"One or two guests is fine", false},
		{"The cell signal is great. Me too", false},
		{"Instant coffee is in the cupboard", false},
		{"We have an Insta Pot and an insta-hot tap", false},
		{"message me on insta", true},
		{"Elevation 2,000 - 3,000 feet, open 24/7, 2.5 baths", false},
		{"Take exit 407 off I-40, then drive 12 miles on Highway 66", false},
		{"Meet @ 3pm", false},
		{"Your trip is at https://better-guests.com/trips", false},
	}
	for _, test := range tests {
		if got := Found(test.text); got != test.want {
			t.Errorf("Found(%q) = %v, want %v", test.text, got, test.want)
		}
	}
}

func TestFoundAcrossCatchesANumberSplitOverMessages(t *testing.T) {
	tests := []struct {
		name    string
		earlier []string
		latest  string
		want    bool
	}{
		{"three pieces", []string{"555", "865"}, "1234", true},
		{"starts at the end of a sentence", []string{"555", "my number is 865"}, "1234", true},
		{"spelled pieces", []string{"five five five", "eight six five"}, "one two three four", true},
		{"short answers", []string{"Sounds good"}, "4821", false},
		{"latest has words", []string{"555", "865"}, "see you at 4", false},
		{"older pieces behind a sentence are left alone", []string{"See you soon", "8655"}, "1234", false},
	}
	for _, test := range tests {
		if got := FoundAcross(test.earlier, test.latest); got != test.want {
			t.Errorf("%s: FoundAcross = %v, want %v", test.name, got, test.want)
		}
	}
}

func TestLeaksWhileTypingHidesAHalfTypedNumber(t *testing.T) {
	tests := []struct {
		draft string
		want  bool
	}{
		{"call me on 865-55", true},
		{"1234", true},
		{"jane@", true},
		{"The code is 4821", false},
		{"See you Friday", false},
	}
	for _, test := range tests {
		if got := LeaksWhileTyping(test.draft); got != test.want {
			t.Errorf("LeaksWhileTyping(%q) = %v, want %v", test.draft, got, test.want)
		}
	}
}

func TestFoundInNameKeepsPeopleCalledZelle(t *testing.T) {
	tests := []struct {
		name string
		want bool
	}{
		{"Zelle R.", false},
		{"Maria S.", false},
		{"Zelle 865-555-1234", true},
		{"@smokycabins", true},
		{"mycabin.com", true},
	}
	for _, test := range tests {
		if got := FoundInName(test.name); got != test.want {
			t.Errorf("FoundInName(%q) = %v, want %v", test.name, got, test.want)
		}
	}
}
