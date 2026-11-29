package feedback

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"slices"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/google/uuid"
)

var (
	ErrInvalidFeedback   = errors.New("that feedback is not valid")
	ErrInvalidMessage    = errors.New("tell us what happened in 4000 characters or fewer")
	ErrInvalidScreenshot = errors.New("attach a PNG or JPEG screenshot of 2 MB or less")
	ErrFeedbackNotFound  = errors.New("that feedback was not found")
	ErrNotAdmin          = errors.New("not found")
)

var (
	kinds      = []Kind{KindBug, KindIdea}
	steps      = []Step{StepGeneral, StepBooking, StepHostApproval, StepArrival, StepCheckout, StepReviews, StepPayout}
	platforms  = []Platform{PlatformWeb, PlatformIOS}
	imageTypes = []string{"image/jpeg", "image/png"}
)

type FeedbackService struct {
	store  Store
	admins AdminChecker
	now    func() time.Time
	newID  func() uuid.UUID
}

func NewFeedbackService(store Store, admins AdminChecker) *FeedbackService {
	return &FeedbackService{store: store, admins: admins, now: time.Now, newID: uuid.New}
}

func (service *FeedbackService) Send(ctx context.Context, senderID uuid.UUID, submission Submission) (Receipt, error) {
	submission.Message = strings.TrimSpace(submission.Message)
	submission.Page = pathOnly(submission.Page)
	screenshotType, err := validate(submission)
	if err != nil {
		return Receipt{}, err
	}
	entry := Entry{
		ID:             service.newID(),
		SenderID:       senderID,
		Submission:     submission,
		ScreenshotType: screenshotType,
		CreatedAt:      service.now().UTC(),
	}
	if err := service.store.Create(ctx, entry); err != nil {
		return Receipt{}, fmt.Errorf("send feedback: %w", err)
	}
	return Receipt{ID: entry.ID, CreatedAt: entry.CreatedAt}, nil
}

func (service *FeedbackService) List(ctx context.Context, adminID uuid.UUID, open bool) ([]Item, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	items, err := service.store.List(ctx, adminID, open, listLimit)
	if err != nil {
		return nil, fmt.Errorf("list feedback: %w", err)
	}
	return items, nil
}

func (service *FeedbackService) Screenshot(ctx context.Context, adminID, feedbackID uuid.UUID) (Screenshot, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return Screenshot{}, err
	}
	screenshot, err := service.store.Screenshot(ctx, adminID, feedbackID)
	if err != nil {
		return Screenshot{}, fmt.Errorf("read screenshot: %w", err)
	}
	return screenshot, nil
}

func (service *FeedbackService) Resolve(ctx context.Context, adminID, feedbackID uuid.UUID) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	if err := service.store.Resolve(ctx, adminID, feedbackID, service.now().UTC()); err != nil {
		return fmt.Errorf("resolve feedback: %w", err)
	}
	return nil
}

func (service *FeedbackService) requireAdmin(ctx context.Context, accountID uuid.UUID) error {
	admin, err := service.admins.IsAdmin(ctx, accountID)
	if err != nil {
		return fmt.Errorf("check admin: %w", err)
	}
	if !admin {
		return ErrNotAdmin
	}
	return nil
}

func validate(submission Submission) (screenshotType string, err error) {
	known := slices.Contains(kinds, submission.Kind) &&
		slices.Contains(steps, submission.Step) &&
		slices.Contains(platforms, submission.Platform)
	if !known || utf8.RuneCountInString(submission.Page) > MaxPageRunes {
		return "", ErrInvalidFeedback
	}
	if submission.Message == "" || utf8.RuneCountInString(submission.Message) > MaxMessageRunes {
		return "", ErrInvalidMessage
	}
	if len(submission.Screenshot) == 0 {
		return "", nil
	}
	screenshotType = http.DetectContentType(submission.Screenshot)
	if len(submission.Screenshot) > MaxScreenshotBytes || !slices.Contains(imageTypes, screenshotType) {
		return "", ErrInvalidScreenshot
	}
	return screenshotType, nil
}

func pathOnly(page string) string {
	path, _, _ := strings.Cut(strings.TrimSpace(page), "?")
	path, _, _ = strings.Cut(path, "#")
	return path
}
