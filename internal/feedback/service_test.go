package feedback

import (
	"bytes"
	"context"
	"errors"
	"strings"
	"testing"
	"time"

	"github.com/google/uuid"
)

var pngHeader = []byte("\x89PNG\r\n\x1a\n")

type storeStub struct{ created []Entry }

func (stub *storeStub) Create(_ context.Context, entry Entry) error {
	stub.created = append(stub.created, entry)
	return nil
}

func (stub *storeStub) List(context.Context, uuid.UUID, bool, int) ([]Item, error) {
	return []Item{}, nil
}

func (stub *storeStub) Screenshot(context.Context, uuid.UUID, uuid.UUID) (Screenshot, error) {
	return Screenshot{}, nil
}

func (stub *storeStub) Resolve(context.Context, uuid.UUID, uuid.UUID, time.Time) error { return nil }

type adminStub bool

func (stub adminStub) IsAdmin(context.Context, uuid.UUID) (bool, error) { return bool(stub), nil }

func valid() Submission {
	return Submission{Kind: KindBug, Step: StepArrival, Message: "The code did not show.", Platform: PlatformWeb, Page: "/trips"}
}

func TestSendRejectsWhatItCannotStore(t *testing.T) {
	cases := map[string]struct {
		change func(*Submission)
		want   error
	}{
		"unknown step":     {func(s *Submission) { s.Step = "lunch" }, ErrInvalidFeedback},
		"unknown kind":     {func(s *Submission) { s.Kind = "rant" }, ErrInvalidFeedback},
		"unknown platform": {func(s *Submission) { s.Platform = "fax" }, ErrInvalidFeedback},
		"blank message":    {func(s *Submission) { s.Message = "  " }, ErrInvalidMessage},
		"long message":     {func(s *Submission) { s.Message = strings.Repeat("a", MaxMessageRunes+1) }, ErrInvalidMessage},
		"not an image":     {func(s *Submission) { s.Screenshot = []byte("<svg onload=alert(1)>") }, ErrInvalidScreenshot},
		"oversize image": {func(s *Submission) {
			s.Screenshot = append(bytes.Clone(pngHeader), make([]byte, MaxScreenshotBytes)...)
		}, ErrInvalidScreenshot},
		"very long address": {func(s *Submission) { s.Page = "/" + strings.Repeat("a", MaxPageRunes) }, ErrInvalidFeedback},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			store := &storeStub{}
			submission := valid()
			test.change(&submission)
			_, err := NewFeedbackService(store, adminStub(false)).Send(context.Background(), uuid.New(), submission)
			if !errors.Is(err, test.want) {
				t.Fatalf("error = %v, want %v", err, test.want)
			}
			if len(store.created) != 0 {
				t.Fatal("stored rejected feedback")
			}
		})
	}
}

func TestSendNeverKeepsTheQueryStringWhichCanHoldPrivateTokens(t *testing.T) {
	store := &storeStub{}
	submission := valid()
	submission.Page = "/unsubscribe?token=secret#part"
	submission.Screenshot = pngHeader
	if _, err := NewFeedbackService(store, adminStub(false)).Send(context.Background(), uuid.New(), submission); err != nil {
		t.Fatal(err)
	}
	if got := store.created[0]; got.Submission.Page != "/unsubscribe" || got.ScreenshotType != "image/png" {
		t.Fatalf("stored %+v", got)
	}
}

func TestOnlyAdminsReadOrCloseFeedback(t *testing.T) {
	service := NewFeedbackService(&storeStub{}, adminStub(false))
	ctx := context.Background()
	if _, err := service.List(ctx, uuid.New(), true); !errors.Is(err, ErrNotAdmin) {
		t.Fatalf("list: %v", err)
	}
	if _, err := service.Screenshot(ctx, uuid.New(), uuid.New()); !errors.Is(err, ErrNotAdmin) {
		t.Fatalf("screenshot: %v", err)
	}
	if err := service.Resolve(ctx, uuid.New(), uuid.New()); !errors.Is(err, ErrNotAdmin) {
		t.Fatalf("resolve: %v", err)
	}
}
