package verification

import (
	"context"
	"errors"
	"fmt"
	"strings"
)

const (
	ProviderPersona       = "persona"
	ProviderStripe        = "stripe"
	stripeSessionIDPrefix = "vs_"
	TestInquiryPrefix     = "test_skip_"
	// NativeInquiryPrefix marks rows written by the native ID check
	// (internal/identity). No outside provider holds them, so provider calls
	// are skipped for them like for test skips.
	NativeInquiryPrefix = "native_"
)

var errProviderNotSetUp = errors.New("identity provider is not set up for this check")

type IdentityProvider interface {
	InquiryCreator
	HandoffInquiryCreator
	InquiryReader
	InquiryResumer
	InquiryRedactor
}

type ProviderRouter struct {
	active  string
	persona IdentityProvider
	stripe  IdentityProvider
}

func NewProviderRouter(config Config) *ProviderRouter {
	var stripeProvider IdentityProvider
	if config.StripeKey != "" {
		stripeProvider = NewStripeIdentityClient(config)
	}
	return newProviderRouter(config.Provider, NewPersonaClient(config, nil), stripeProvider)
}

func newProviderRouter(active string, persona, stripeProvider IdentityProvider) *ProviderRouter {
	return &ProviderRouter{active: active, persona: persona, stripe: stripeProvider}
}

func providerOf(inquiryID string) string {
	if strings.HasPrefix(inquiryID, stripeSessionIDPrefix) {
		return ProviderStripe
	}
	return ProviderPersona
}

func (router *ProviderRouter) named(name string) (IdentityProvider, error) {
	if name != ProviderStripe {
		return router.persona, nil
	}
	if router.stripe == nil {
		return nil, fmt.Errorf("%w: %s", errProviderNotSetUp, name)
	}
	return router.stripe, nil
}

func (router *ProviderRouter) CreateInquiry(ctx context.Context, templateID, referenceID string) (Inquiry, error) {
	provider, err := router.named(router.active)
	if err != nil {
		return Inquiry{}, err
	}
	return provider.CreateInquiry(ctx, templateID, referenceID)
}

func (router *ProviderRouter) CreateHandoffInquiry(ctx context.Context, templateID, referenceID string) (Inquiry, error) {
	provider, err := router.named(router.active)
	if err != nil {
		return Inquiry{}, err
	}
	return provider.CreateHandoffInquiry(ctx, templateID, referenceID)
}

func skippedForTesting(inquiryID string) bool {
	return strings.HasPrefix(inquiryID, TestInquiryPrefix) || strings.HasPrefix(inquiryID, NativeInquiryPrefix)
}

func (router *ProviderRouter) GetInquiry(ctx context.Context, inquiryID string) (InquirySnapshot, error) {
	if skippedForTesting(inquiryID) {
		return InquirySnapshot{}, fmt.Errorf("%w: %s was skipped for testing", errProviderNotSetUp, inquiryID)
	}
	provider, err := router.named(providerOf(inquiryID))
	if err != nil {
		return InquirySnapshot{}, err
	}
	return provider.GetInquiry(ctx, inquiryID)
}

func (router *ProviderRouter) ResumeInquiry(ctx context.Context, inquiryID string) (Inquiry, error) {
	if skippedForTesting(inquiryID) || providerOf(inquiryID) != router.active {
		return Inquiry{}, fmt.Errorf("%w: %s was started with another provider", errProviderNotSetUp, inquiryID)
	}
	provider, err := router.named(router.active)
	if err != nil {
		return Inquiry{}, err
	}
	return provider.ResumeInquiry(ctx, inquiryID)
}

func (router *ProviderRouter) RedactInquiry(ctx context.Context, inquiryID string) error {
	if skippedForTesting(inquiryID) {
		return nil
	}
	provider, err := router.named(providerOf(inquiryID))
	if err != nil {
		return err
	}
	return provider.RedactInquiry(ctx, inquiryID)
}
