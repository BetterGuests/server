package listings

import (
	"context"
	"errors"
	"testing"

	"github.com/google/uuid"
)

func TestCreateListingBlocksContactDetailsInGuestFacingText(t *testing.T) {
	tests := map[string]func(*CreateListingInput){
		"title":       func(input *CreateListingInput) { input.Title = "Cabin 865-555-1234" },
		"description": func(input *CreateListingInput) { input.Description = "A quiet house. Book at www.mycabin.com" },
		"second line": func(input *CreateListingInput) { input.Address.Line2 = "Venmo only" },
	}
	for name, change := range tests {
		input := validCreateInput()
		change(&input)
		store := &listingStoreStub{}
		_, err := NewListingService(store).CreateListing(context.Background(), uuid.New(), input)
		if !errors.Is(err, ErrListingContact) || !errors.Is(err, ErrInvalidListing) {
			t.Errorf("%s: error = %v, want %v", name, err, ErrListingContact)
		}
	}
}
