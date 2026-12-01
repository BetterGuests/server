package messages

import (
	"context"
	"errors"
	"testing"
	"time"

	"github.com/google/uuid"
)

func TestSendBlocksContactDetailsFromTheHostOnly(t *testing.T) {
	hostID, guestID := uuid.New(), uuid.New()
	tests := []struct {
		name   string
		sender uuid.UUID
		body   string
		want   error
	}{
		{"host phone number", hostID, "Text me at 865-555-1234", ErrContactDetails},
		{"host payment app", hostID, "Venmo me", ErrContactDetails},
		{"host door code", hostID, "The code is 4821", nil},
		{"guest phone number", guestID, "I am on 865-555-1234", nil},
	}
	for _, test := range tests {
		store := &storeStub{participants: Participants{GuestID: guestID, HostID: hostID}}
		_, err := NewMessageService(store).Send(context.Background(), test.sender, uuid.New(), Draft{Body: test.body})
		if !errors.Is(err, test.want) {
			t.Errorf("%s: error = %v, want %v", test.name, err, test.want)
		}
		if test.want != nil && store.insertCalls != 0 {
			t.Errorf("%s: the blocked message was stored", test.name)
		}
	}
}

func TestSendBlocksTheLastPieceOfASplitNumber(t *testing.T) {
	hostID := uuid.New()
	now := time.Now()
	store := &storeStub{
		participants: Participants{GuestID: uuid.New(), HostID: hostID},
		page: []Message{
			{SenderID: hostID, Body: "555", CreatedAt: now.Add(-time.Minute)},
			{SenderID: hostID, Body: "865", CreatedAt: now.Add(-2 * time.Minute)},
		},
	}
	_, err := NewMessageService(store).Send(context.Background(), hostID, uuid.New(), Draft{Body: "1234"})
	if !errors.Is(err, ErrContactDetails) {
		t.Fatalf("error = %v, want %v", err, ErrContactDetails)
	}
}

func TestTypingHidesAHostNumberFromTheGuest(t *testing.T) {
	hostID := uuid.New()
	store := &storeStub{participants: Participants{GuestID: uuid.New(), HostID: hostID}}
	publisher := &publisherStub{}
	service := NewMessageService(store).WithPublisher(publisher).WithFocus(publisher)

	if err := service.Typing(context.Background(), hostID, uuid.New(), TypingUpdate{Draft: "call 865-555-12"}); err != nil {
		t.Fatal(err)
	}
	if payload, _ := publisher.events[0].payload.(TypingEvent); payload.Draft != "" {
		t.Fatalf("draft = %q, want it hidden", payload.Draft)
	}
}
