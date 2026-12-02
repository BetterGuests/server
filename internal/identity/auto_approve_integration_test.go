package identity

import (
	"testing"
	"time"

	"github.com/google/uuid"
)

func autoApproveLicense() LicenseFacts {
	return LicenseFacts{
		Read: true, Jurisdiction: "AZ", Country: "USA",
		BirthDate: time.Date(1985, 4, 2, 0, 0, 0, 0, time.UTC),
		ExpiresOn: time.Now().AddDate(3, 0, 0),
		Name:      NameParts{First: "JASON", Last: "COAWETTE"},
	}
}

func (f fixture) sendLicense(t *testing.T, service *Service, account uuid.UUID, typed AccountName) Session {
	t.Helper()
	started, err := service.Start(f.ctx, account, true, PolicyVersion, "")
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	for _, side := range []Side{SideFront, SideBack} {
		if _, _, err := service.Upload(f.ctx, account, started.Session.ID, DriversLicense, side, syntheticPhoto(t), Issuer{Region: "AZ"}); err != nil {
			t.Fatalf("upload %s: %v", side, err)
		}
	}
	ctx := WithAccountName(f.ctx, typed)
	sent, err := service.Submit(ctx, account, started.Session.ID, Issuer{Region: "AZ"})
	if err != nil {
		t.Fatalf("submit: %v", err)
	}
	return sent
}

func TestCleanReadWithMatchingNameIsApprovedWithoutAPerson(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{license: autoApproveLicense()}).WithAutoApprove(true)
	sent := f.sendLicense(t, service, guest, AccountName{"Jason", "Coawette"})
	if sent.State != StateVerified {
		t.Fatalf("state = %s", sent.State)
	}
	if !f.passedVerification(t, guest) {
		t.Fatal("no verification record was written")
	}
}

func TestNameMismatchWaitsForAPerson(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{license: autoApproveLicense()}).WithAutoApprove(true)
	sent := f.sendLicense(t, service, guest, AccountName{"Someone", "Else"})
	if sent.State != StateManualReview || f.passedVerification(t, guest) {
		t.Fatalf("state = %s", sent.State)
	}
}

func TestAutoApproveOffLeavesCleanReadsForAPerson(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{license: autoApproveLicense()}).WithAutoApprove(false)
	sent := f.sendLicense(t, service, guest, AccountName{"Jason", "Coawette"})
	if sent.State != StateManualReview {
		t.Fatalf("state = %s", sent.State)
	}
}

func TestDatabaseRefusesToAutoApproveAnUncleanSession(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	service := NewService(f.store, f.objects, scriptedReader{license: autoApproveLicense()}).WithAutoApprove(false)
	sent := f.sendLicense(t, service, guest, AccountName{"Someone", "Else"})
	if _, err := f.store.AutoApprove(f.ctx, guest, sent.ID); err == nil {
		t.Fatal("the database auto approved a session whose name did not match")
	}
	other := f.accounts(t, 1)[0]
	clean := f.sendLicense(t, service, other, AccountName{"Jason", "Coawette"})
	if _, err := f.store.AutoApprove(f.ctx, guest, clean.ID); err == nil {
		t.Fatal("an account auto approved someone else's session")
	}
}
