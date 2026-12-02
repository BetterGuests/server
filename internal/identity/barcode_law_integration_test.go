package identity

import (
	"errors"
	"testing"
)

func TestATexasLicenseIsCheckedFromTheFrontAlone(t *testing.T) {
	f := newFixture(t)
	guest := f.accounts(t, 1)[0]
	reads := 0
	service := NewService(f.store, f.objects, countingReader{license: missouriLicense, reads: &reads})
	started, err := service.Start(f.ctx, guest, true, PolicyVersion, "")
	if err != nil {
		t.Fatal(err)
	}
	texas := Issuer{Region: "TX"}
	if _, _, err := service.Upload(f.ctx, guest, started.Session.ID, DriversLicense, SideFront, syntheticPhoto(t), texas); err != nil {
		t.Fatal(err)
	}
	// Without the issuer answer a Missouri-style check would want the back.
	if _, err := service.Submit(f.ctx, guest, started.Session.ID, Issuer{Region: "MO"}); !errors.Is(err, ErrSidesMissing) {
		t.Fatalf("err = %v", err)
	}
	done, err := service.Submit(f.ctx, guest, started.Session.ID, texas)
	if err != nil {
		t.Fatal(err)
	}
	if done.State != StateManualReview || reads != 0 {
		t.Fatalf("state %s after %d barcode reads", done.State, reads)
	}
}
