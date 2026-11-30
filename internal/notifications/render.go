package notifications

import (
	"bytes"
	_ "embed"
	"fmt"
	"html/template"
	"net/url"
	"strings"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

//go:embed letter.gohtml
var letterSource string

var letterTemplate = template.Must(template.New("letter").Parse(letterSource))

func renderLetter(content letter) (string, error) {
	var page bytes.Buffer
	if err := letterTemplate.Execute(&page, content); err != nil {
		return "", fmt.Errorf("render email: %w", err)
	}
	return page.String(), nil
}

func (service *MailService) letterFor(item PendingEmail, booking *BookingDetails, unsubscribeURL string) letter {
	content := letter{
		Subject:        item.Title,
		Headline:       item.Title,
		Intro:          item.Body,
		HomeURL:        service.webURL,
		LogoURL:        service.webURL + emailLogoPath,
		LeatherURL:     service.webURL + emailLeatherPath,
		Primary:        letterLink{Label: buttonLabel(item), URL: service.webURL + emailPath(item)},
		UnsubscribeURL: unsubscribeURL,
	}
	if booking == nil {
		return content
	}
	content.Trip = service.tripFor(*booking)
	if booking.Status != statusConfirmed && booking.Status != statusRequested {
		return content
	}
	content.Secondary = service.messageLink(*booking)
	if item.Kind == KindArrivalReady && !booking.IsHost {
		addAddress(&content, *booking)
	}
	if item.Kind == KindBookingConfirmed && booking.Status == statusConfirmed {
		welcome(&content, *booking)
	}
	if item.Kind == KindBookingConfirmed || item.Kind == KindBookingRequested {
		content.Money, content.MoneyNote = moneyFor(*booking)
	}
	return content
}

func buttonLabel(item PendingEmail) string {
	if item.ForTeam {
		return "Open admin"
	}
	switch item.Kind {
	case KindBookingRequested:
		return "Review request"
	case kindNewMessage:
		return "Reply"
	case KindReviewInvite:
		return "Write a review"
	case kindPhotosWaiting:
		return "Review photos"
	case kindPhotoRetake:
		return "Retake photo"
	case kindIDExpiring, kindIdentityInReview, kindNativeIDResult:
		return "Check your ID"
	case kindNativeIDReview:
		return "Review ID checks"
	case kindListingPaused, kindListingUnpaused:
		return "Open hosting"
	case KindArrivalReady:
		return "See check-in details"
	case KindArrivalGuideNeeded:
		return "Add check-in details"
	case KindCheckOutReminder:
		return "See checkout steps"
	case KindReviewPublished:
		return "Read the review"
	case KindPayoutSent, KindPayoutOnHold:
		return "See payouts"
	case KindPayoutSetupNeeded:
		return "Set up payouts"
	case KindCashbackPaid, KindCashbackEarned:
		return "See your cashback"
	}
	return "View booking"
}

func (service *MailService) tripFor(booking BookingDetails) *letterTrip {
	trip := &letterTrip{
		Title:    booking.ListingTitle,
		Subtitle: place(booking),
		CheckIn:  letterDate{Day: booking.StartsOn.Format(longDayLayout), Time: clockLabel(booking.CheckInTime)},
		CheckOut: letterDate{Day: booking.EndsOn.Format(longDayLayout), Time: clockLabel(booking.CheckOutTime)},
	}
	if booking.HasPhoto && service.apiURL != "" {
		trip.PhotoURL = service.apiURL + fmt.Sprintf(listingCoverPath, booking.ListingID)
	}
	return trip
}

func place(booking BookingDetails) string {
	where := joinFilled(", ", booking.City, booking.Region)
	who := ""
	if !booking.IsHost && booking.HostName != "" {
		who = "Hosted by " + booking.HostName
	}
	if booking.IsHost && booking.GuestName != "" {
		who = "Guest: " + booking.GuestName
	}
	return joinFilled(" · ", where, who)
}

func joinFilled(separator string, parts ...string) string {
	filled := make([]string, 0, len(parts))
	for _, part := range parts {
		if part != "" {
			filled = append(filled, part)
		}
	}
	return strings.Join(filled, separator)
}

func (service *MailService) messageLink(booking BookingDetails) letterLink {
	if booking.ConversationID == uuid.Nil {
		return letterLink{}
	}
	name, prefix := booking.HostName, guestMessagesPrefix
	if booking.IsHost {
		name, prefix = booking.GuestName, hostMessagesPrefix
	}
	if name == "" {
		name = "them"
	}
	return letterLink{Label: "Message " + name, URL: service.webURL + prefix + booking.ConversationID.String()}
}

func welcome(content *letter, booking BookingDetails) {
	if booking.IsHost {
		guest := booking.GuestName
		if guest == "" {
			guest = missingGuestName
		}
		content.Headline = fmt.Sprintf("New booking confirmed! %s arrives %s.", guest, booking.StartsOn.Format(dayLayout))
		content.Intro = fmt.Sprintf("Send a message to welcome %s or to confirm check-in details.", guest)
		content.StepsTitle = "Get ready for the arrival"
		content.Steps = []letterStep{
			{Title: "Share check-in details", Body: "Make sure your guest knows how to find the place and get in."},
			{Title: "Tidy up", Body: "Clean the shared spaces and set out fresh linens and towels."},
		}
		return
	}
	content.Headline = "Your reservation is confirmed"
	if booking.City != "" {
		content.Intro = fmt.Sprintf("You're going to %s.", booking.City)
	}
	addAddress(content, booking)
	content.StepsTitle = "Know what to expect"
	content.Steps = []letterStep{
		{Title: "Check-in details", Body: "Entry instructions show on your trip page 48 hours before check-in, once free cancellation has ended."},
		{Title: "House rules", Body: "Read the house rules on your trip page before you arrive."},
	}
}

func addAddress(content *letter, booking BookingDetails) {
	if booking.AddressLine1 == "" {
		return
	}
	address := joinFilled(", ", booking.AddressLine1, booking.AddressLine2, booking.City,
		joinFilled(" ", booking.Region, booking.PostalCode))
	content.Facts = append(content.Facts, letterFact{
		Label: "Address",
		Value: address,
		Link:  letterLink{Label: "Get directions", URL: mapsSearchURL + url.QueryEscape(address)},
	})
}

func (service *MailService) picksLetter(digest Digest, unsubscribeURL string) letter {
	content := letter{
		Subject:        picksSubject,
		Headline:       picksSubject,
		Intro:          "Picked from places you searched for or looked at lately.",
		HomeURL:        service.webURL,
		LogoURL:        service.webURL + emailLogoPath,
		LeatherURL:     service.webURL + emailLeatherPath,
		Primary:        letterLink{Label: "Explore more stays", URL: service.webURL + browsePath},
		PostalAddress:  []string{"Better Guests, LLC", "9039 Cross Park Dr. 30086", "Knoxville, TN 37923"},
		UnsubscribeURL: unsubscribeURL,
	}
	for _, pick := range digest.Picks {
		card := letterCard{
			Title:    pick.Title,
			Subtitle: joinFilled(", ", pick.City, pick.Region),
			URL:      service.webURL + listingPathPrefix + pick.ListingID.String(),
		}
		if strings.EqualFold(pick.Currency, usdCurrency) {
			card.Price = dollars(pick.NightlyCents) + " a night"
		}
		if pick.HasPhoto {
			card.PhotoURL = service.apiURL + fmt.Sprintf(listingCoverPath, pick.ListingID)
		}
		content.Cards = append(content.Cards, card)
	}
	return content
}

func picksText(content letter) string {
	lines := []string{content.Intro}
	for _, card := range content.Cards {
		lines = append(lines, joinFilled(" · ", card.Title, card.Subtitle, card.Price)+"\n"+card.URL)
	}
	lines = append(lines, "Stop these emails: "+content.UnsubscribeURL, strings.Join(content.PostalAddress, "\n"))
	return strings.Join(lines, "\n\n")
}

func moneyFor(booking BookingDetails) ([]letterLine, string) {
	if booking.AmountCents <= 0 || !strings.EqualFold(booking.Currency, usdCurrency) {
		return nil, ""
	}
	stay := booking.AmountCents - booking.GuestFeeCents
	nights := stay - booking.CleaningFeeCents
	lines := []letterLine{{Label: nightsLabel(booking, nights), Amount: dollars(nights)}}
	if booking.CleaningFeeCents > 0 {
		lines = append(lines, letterLine{Label: cleaningFeeLabel, Amount: dollars(booking.CleaningFeeCents)})
	}
	if booking.GuestFeeCents > 0 {
		lines = append(lines, letterLine{Label: "Service fee", Amount: dollars(booking.GuestFeeCents)})
	}
	if !booking.IsHost {
		note := ""
		if booking.CleaningFeeCents > 0 {
			note = guestCleaningFeeNote
		}
		return append(lines, letterLine{Label: "Total (USD)", Amount: dollars(booking.AmountCents), Strong: true}), note
	}
	if booking.CleaningFeeCents > 0 {
		return hostCleaningFeeLines(lines, booking, nights), hostCleaningFeeNote
	}
	fee := fees.HostShare(stay)
	return append(lines,
		letterLine{Label: "Guest pays", Amount: dollars(booking.AmountCents), Strong: true},
		letterLine{Label: "Better Guests fee", Amount: "-" + dollars(fee+booking.GuestFeeCents)},
		letterLine{Label: "You earn", Amount: dollars(stay - fee), Strong: true},
	), "Any cashback your guest earns for chores comes out of this amount."
}

func hostCleaningFeeLines(lines []letterLine, booking BookingDetails, nightsCents int) []letterLine {
	fee := fees.HostShare(nightsCents)
	return append(lines,
		letterLine{Label: "Guest pays", Amount: dollars(booking.AmountCents), Strong: true},
		letterLine{Label: "Cleaning fee set aside for chores", Amount: "-" + dollars(booking.CleaningFeeCents)},
		letterLine{Label: "Better Guests fee", Amount: "-" + dollars(fee+booking.GuestFeeCents)},
		letterLine{Label: "You earn at least", Amount: dollars(nightsCents - fee), Strong: true},
	)
}

func nightsLabel(booking BookingDetails, stayCents int) string {
	nights := int(booking.EndsOn.Sub(booking.StartsOn) / (24 * time.Hour))
	count := fmt.Sprintf("%d nights", nights)
	if nights == 1 {
		count = "1 night"
	}
	if booking.NightlyCents*nights != stayCents {
		return count
	}
	return dollars(booking.NightlyCents) + " x " + count
}
