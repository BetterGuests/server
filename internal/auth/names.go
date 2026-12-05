package auth

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"strings"
	"unicode"
	"unicode/utf8"

	clerk "github.com/clerk/clerk-sdk-go/v2"
	"github.com/clerk/clerk-sdk-go/v2/user"
	"golang.org/x/text/unicode/norm"
)

const (
	maxNamePartRunes = 40
	maxPhotoURLBytes = 2000
	namePlaceholder  = ""
)

var ErrNoDisplayName = errors.New("clerk user has no name")

var ErrNoVerifiedEmail = errors.New("clerk user has no verified primary email")

const verifiedStatus = "verified"

type userGetter interface {
	Get(ctx context.Context, id string) (*clerk.User, error)
}

type AccountSignIn struct {
	CanDelete bool
	Emails    []string
}

type ClerkAccountRemover struct{ users userRemover }

type userRemover interface {
	Get(ctx context.Context, id string) (*clerk.User, error)
	Delete(ctx context.Context, id string) (*clerk.DeletedResource, error)
}

func NewClerkAccountRemover(cfg ClerkConfig) (*ClerkAccountRemover, error) {
	if cfg.SecretKey == "" {
		return nil, errors.New("clerk secret key is required")
	}
	client := user.NewClient(&clerk.ClientConfig{
		BackendConfig: clerk.BackendConfig{Key: &cfg.SecretKey},
	})
	return &ClerkAccountRemover{users: client}, nil
}

func (remover *ClerkAccountRemover) SignIn(ctx context.Context, clerkUserID string) (AccountSignIn, error) {
	profile, err := remover.users.Get(ctx, clerkUserID)
	if err != nil {
		return AccountSignIn{}, fmt.Errorf("fetch clerk user: %w", err)
	}
	signIn := AccountSignIn{CanDelete: profile.DeleteSelfEnabled}
	for _, address := range profile.EmailAddresses {
		if address.Verification != nil && address.Verification.Status == verifiedStatus {
			signIn.Emails = append(signIn.Emails, address.EmailAddress)
		}
	}
	return signIn, nil
}

func (remover *ClerkAccountRemover) Remove(ctx context.Context, clerkUserID string) error {
	_, err := remover.users.Delete(ctx, clerkUserID)
	var apiError *clerk.APIErrorResponse
	if errors.As(err, &apiError) && apiError.HTTPStatusCode == http.StatusNotFound {
		return nil
	}
	if err != nil {
		return fmt.Errorf("delete clerk user: %w", err)
	}
	return nil
}

type PublicProfile struct {
	DisplayName string
	AvatarURL   string
}

type ClerkNameFetcher struct{ users userGetter }

func NewClerkNameFetcher(cfg ClerkConfig) (*ClerkNameFetcher, error) {
	if cfg.SecretKey == "" {
		return nil, errors.New("clerk secret key is required")
	}
	client := user.NewClient(&clerk.ClientConfig{
		BackendConfig: clerk.BackendConfig{Key: &cfg.SecretKey},
	})
	return &ClerkNameFetcher{users: client}, nil
}

func (fetcher *ClerkNameFetcher) PublicProfile(ctx context.Context, clerkUserID string) (PublicProfile, error) {
	profile, err := fetcher.users.Get(ctx, clerkUserID)
	if err != nil {
		return PublicProfile{}, fmt.Errorf("fetch clerk user: %w", err)
	}
	name := PublicName(deref(profile.FirstName), deref(profile.LastName))
	if name == namePlaceholder {
		return PublicProfile{}, ErrNoDisplayName
	}
	return PublicProfile{DisplayName: name, AvatarURL: uploadedPhoto(profile)}, nil
}

func (fetcher *ClerkNameFetcher) LegalName(ctx context.Context, clerkUserID string) (string, string, error) {
	profile, err := fetcher.users.Get(ctx, clerkUserID)
	if err != nil {
		return "", "", fmt.Errorf("fetch clerk user: %w", err)
	}
	return strings.TrimSpace(deref(profile.FirstName)), strings.TrimSpace(deref(profile.LastName)), nil
}

func uploadedPhoto(profile *clerk.User) string {
	url := deref(profile.ImageURL)
	if !profile.HasImage || !strings.HasPrefix(url, "https://") || len(url) > maxPhotoURLBytes {
		return ""
	}
	return url
}

func (fetcher *ClerkNameFetcher) VerifiedEmail(ctx context.Context, clerkUserID string) (string, error) {
	profile, err := fetcher.users.Get(ctx, clerkUserID)
	if err != nil {
		return "", fmt.Errorf("fetch clerk user: %w", err)
	}
	primary := deref(profile.PrimaryEmailAddressID)
	for _, address := range profile.EmailAddresses {
		if address.ID == primary && address.Verification != nil && address.Verification.Status == verifiedStatus {
			return address.EmailAddress, nil
		}
	}
	return "", ErrNoVerifiedEmail
}

// VerifiedPhone returns the account's verified mobile number in E.164 form
// (the primary one if verified, else any verified one), or "" if it has
// none. Progressive verification stores only a keyed hash of it.
func (fetcher *ClerkNameFetcher) VerifiedPhone(ctx context.Context, clerkUserID string) (string, error) {
	profile, err := fetcher.users.Get(ctx, clerkUserID)
	if err != nil {
		return "", fmt.Errorf("fetch clerk user: %w", err)
	}
	primary := deref(profile.PrimaryPhoneNumberID)
	found := ""
	for _, number := range profile.PhoneNumbers {
		if number == nil || number.Verification == nil || number.Verification.Status != verifiedStatus {
			continue
		}
		if number.ID == primary {
			return number.PhoneNumber, nil
		}
		if found == "" {
			found = number.PhoneNumber
		}
	}
	return found, nil
}

func PublicName(first, last string) string {
	first = clip(strings.TrimSpace(visible(first)))
	last = strings.TrimSpace(visible(last))
	switch {
	case first == "" && last == "":
		return namePlaceholder
	case last == "":
		return first
	case first == "":
		return clip(last)
	}
	initial, _ := utf8.DecodeRuneInString(last)
	return first + " " + strings.ToUpper(string(initial)) + "."
}

// visible composes a name one way (NFC) and drops characters that change how
// it looks without being seen: text-direction overrides, zero-width spaces and
// control characters. Otherwise another member could pass for "Maria S." with
// a name that only renders like it. Zero-width joiners stay, because Persian
// and Indic names need them.
func visible(part string) string {
	return strings.Map(func(r rune) rune {
		if r == '‌' || r == '‍' {
			return r
		}
		if unicode.IsControl(r) || unicode.Is(unicode.Cf, r) {
			return -1
		}
		return r
	}, norm.NFC.String(part))
}

func clip(part string) string {
	if utf8.RuneCountInString(part) <= maxNamePartRunes {
		return part
	}
	return string([]rune(part)[:maxNamePartRunes])
}

func deref(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}
