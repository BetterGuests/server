package verification

import (
	"context"
	"testing"
)

type recordingProvider struct {
	name  string
	calls *[]string
}

func (provider recordingProvider) record(action string) {
	*provider.calls = append(*provider.calls, provider.name+" "+action)
}

func (provider recordingProvider) CreateInquiry(context.Context, string, string) (Inquiry, error) {
	provider.record("create")
	return Inquiry{}, nil
}

func (provider recordingProvider) CreateHandoffInquiry(context.Context, string, string) (Inquiry, error) {
	provider.record("handoff")
	return Inquiry{}, nil
}

func (provider recordingProvider) GetInquiry(_ context.Context, id string) (InquirySnapshot, error) {
	provider.record("get " + id)
	return InquirySnapshot{}, nil
}

func (provider recordingProvider) ResumeInquiry(_ context.Context, id string) (Inquiry, error) {
	provider.record("resume " + id)
	return Inquiry{}, nil
}

func (provider recordingProvider) RedactInquiry(_ context.Context, id string) error {
	provider.record("redact " + id)
	return nil
}

func router(active string, withStripe bool) (*ProviderRouter, *[]string) {
	calls := &[]string{}
	var stripeProvider IdentityProvider
	if withStripe {
		stripeProvider = recordingProvider{"stripe", calls}
	}
	return newProviderRouter(active, recordingProvider{"persona", calls}, stripeProvider), calls
}

func TestNewChecksGoToTheChosenProvider(t *testing.T) {
	for _, active := range []string{ProviderPersona, ProviderStripe} {
		providers, calls := router(active, true)
		_, _ = providers.CreateInquiry(context.Background(), "itmpl_x", "account")
		_, _ = providers.CreateHandoffInquiry(context.Background(), "itmpl_x", "account")
		if len(*calls) != 2 || (*calls)[0] != active+" create" || (*calls)[1] != active+" handoff" {
			t.Fatalf("active %s: calls = %v", active, *calls)
		}
	}
}

func TestExistingChecksStayWithTheProviderThatMadeThem(t *testing.T) {
	for _, active := range []string{ProviderPersona, ProviderStripe} {
		providers, calls := router(active, true)
		for _, id := range []string{"inq_1", "vs_1"} {
			if _, err := providers.GetInquiry(context.Background(), id); err != nil {
				t.Fatal(err)
			}
			if err := providers.RedactInquiry(context.Background(), id); err != nil {
				t.Fatal(err)
			}
		}
		want := []string{"persona get inq_1", "persona redact inq_1", "stripe get vs_1", "stripe redact vs_1"}
		for index, call := range want {
			if (*calls)[index] != call {
				t.Fatalf("active %s: calls = %v", active, *calls)
			}
		}
	}
}

func TestAnOpenCheckFromTheOtherProviderIsNotResumed(t *testing.T) {
	providers, calls := router(ProviderStripe, true)
	if _, err := providers.ResumeInquiry(context.Background(), "inq_1"); err == nil || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
}

func TestAStripeCheckWithoutStripeSettingsIsAnError(t *testing.T) {
	providers, calls := router(ProviderPersona, false)
	if _, err := providers.GetInquiry(context.Background(), "vs_1"); err == nil {
		t.Fatal("expected an error")
	}
	if err := providers.RedactInquiry(context.Background(), "vs_1"); err == nil || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
}

func TestPersonaStaysTheProviderUnlessStripeIsChosenAndSetUp(t *testing.T) {
	persona := map[string]string{"PERSONA_API_KEY": "persona_sandbox_k", "PERSONA_TEMPLATE_ID": "itmpl_x", "PERSONA_WEBHOOK_SECRET": "s"}
	stripeSettings := map[string]string{
		"IDENTITY_PROVIDER": "stripe", "STRIPE_IDENTITY_SECRET_KEY": "rk_test_x",
		"STRIPE_IDENTITY_WEBHOOK_SECRET": "whsec_x", "APP_WEB_URL": "https://app.example.com/",
	}
	read := func(settings ...map[string]string) (Config, error) {
		return configFromLookup(func(name string) string {
			for _, values := range settings {
				if value, found := values[name]; found {
					return value
				}
			}
			return ""
		})
	}

	config, err := read(persona)
	if err != nil || config.Provider != ProviderPersona {
		t.Fatalf("config = %+v err = %v", config, err)
	}
	config, err = read(persona, stripeSettings)
	if err != nil || config.Provider != ProviderStripe || config.WebURL != "https://app.example.com" {
		t.Fatalf("config = %+v err = %v", config, err)
	}
	for _, missing := range []string{"STRIPE_IDENTITY_SECRET_KEY", "STRIPE_IDENTITY_WEBHOOK_SECRET", "APP_WEB_URL"} {
		if _, err := read(map[string]string{missing: ""}, persona, stripeSettings); err == nil {
			t.Fatalf("expected an error without %s", missing)
		}
	}
	if _, err := read(map[string]string{"IDENTITY_PROVIDER": "onfido"}, persona); err == nil {
		t.Fatal("expected an error for an unknown provider")
	}
}

func TestASkippedTestCheckNeverReachesAProvider(t *testing.T) {
	providers, calls := router(ProviderStripe, true)
	id := TestInquiryPrefix + "abc"
	if err := providers.RedactInquiry(context.Background(), id); err != nil {
		t.Fatal(err)
	}
	if _, err := providers.GetInquiry(context.Background(), id); err == nil || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
}

func TestANativeCheckNeverReachesAProvider(t *testing.T) {
	providers, calls := router(ProviderPersona, true)
	id := NativeInquiryPrefix + "0123456789abcdef0123456789abcdef"
	if err := providers.RedactInquiry(context.Background(), id); err != nil {
		t.Fatal(err)
	}
	if _, err := providers.GetInquiry(context.Background(), id); err == nil {
		t.Fatal("a native check was looked up at a provider")
	}
	if _, err := providers.ResumeInquiry(context.Background(), id); err == nil || len(*calls) != 0 {
		t.Fatalf("err = %v calls = %v", err, *calls)
	}
}
