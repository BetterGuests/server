package cashback

import (
	"bytes"
	"context"
	"errors"
	"image"
	"image/jpeg"
	"strings"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/google/uuid"
)

type memoryStore struct {
	state       BookingState
	stateErr    error
	submissions map[string]Submission
	refunds     map[string]Refund
	settlement  SettlementState
	hostID      uuid.UUID
	guestID     uuid.UUID
	bookingPlan []byte
	listingPlan []byte

	bookingCleaningFee int
	listingCleaningFee int
}

func (store *memoryStore) BookingTerms(context.Context, uuid.UUID, uuid.UUID) (chores.Terms, error) {
	return chores.Terms{Plan: store.bookingPlan, CleaningFeeCents: store.bookingCleaningFee}, nil
}

func (store *memoryStore) ListingTerms(_ context.Context, hostID, _ uuid.UUID) (chores.Terms, error) {
	if hostID != store.hostID {
		return chores.Terms{}, ErrListingNotFound
	}
	return chores.Terms{Plan: store.listingPlan, CleaningFeeCents: store.listingCleaningFee}, nil
}

func (store *memoryStore) SaveListingPlan(_ context.Context, _, _ uuid.UUID, plan []byte) error {
	store.listingPlan = plan
	return nil
}

func newMemoryStore(hostID uuid.UUID) *memoryStore {
	return &memoryStore{
		state:       BookingState{BookingStatus: "confirmed", PaymentStatus: "succeeded", PaymentIntentID: "pi_1", AmountCents: 60000, EndsOn: stayEndsOn, Checkout: Checkout{ScheduledAt: scheduledCheckout}},
		submissions: map[string]Submission{},
		refunds:     map[string]Refund{},
		hostID:      hostID,
	}
}

func (store *memoryStore) BookingState(context.Context, uuid.UUID, uuid.UUID) (BookingState, error) {
	return store.state, store.stateErr
}

func (store *memoryStore) SaveSubmission(_ context.Context, submission Submission) (Submission, error) {
	existing, found := store.submissions[submission.TaskKey]
	if found && existing.Status != TaskRetake {
		return Submission{}, ErrSubmissionLocked
	}
	store.submissions[submission.TaskKey] = submission
	return submission, nil
}

func (store *memoryStore) ListSubmissions(context.Context, uuid.UUID, uuid.UUID) ([]Submission, error) {
	var all []Submission
	for _, submission := range store.submissions {
		all = append(all, submission)
	}
	return all, nil
}

func (store *memoryStore) ListRefunds(context.Context, uuid.UUID, uuid.UUID) ([]Refund, error) {
	var all []Refund
	for _, refund := range store.refunds {
		all = append(all, refund)
	}
	return all, nil
}

func (store *memoryStore) HostBooking(_ context.Context, hostID uuid.UUID, bookingID uuid.UUID) (HostBooking, error) {
	if hostID != store.hostID {
		return HostBooking{}, ErrBookingNotFound
	}
	return HostBooking{BookingID: bookingID, GuestID: store.guestID, ListingTitle: "Emerald Escape"}, nil
}

func (store *memoryStore) ListPendingForHost(_ context.Context, hostID uuid.UUID, earliestEndsOn time.Time) ([]WaitingPhoto, error) {
	pending := []WaitingPhoto{}
	if hostID != store.hostID || store.state.EndsOn.Before(earliestEndsOn) {
		return pending, nil
	}
	for _, submission := range store.submissions {
		if submission.Status == TaskChecking {
			pending = append(pending, WaitingPhoto{
				Submission: submission, ListingTitle: "Emerald Escape", GuestName: "Maria S.",
				StartsOn: store.state.EndsOn.AddDate(0, 0, -2), EndsOn: store.state.EndsOn,
			})
		}
	}
	return pending, nil
}

func (store *memoryStore) LoadReviewTarget(_ context.Context, _ uuid.UUID, submissionID uuid.UUID) (ReviewTarget, error) {
	for _, submission := range store.submissions {
		if submission.ID == submissionID {
			return ReviewTarget{Submission: submission, HostID: store.hostID, EndsOn: store.state.EndsOn}, nil
		}
	}
	return ReviewTarget{}, ErrSubmissionNotFound
}

func (store *memoryStore) ApplyReview(_ context.Context, _ uuid.UUID, submissionID uuid.UUID, status TaskStatus, note string, at time.Time) error {
	for key, submission := range store.submissions {
		if submission.ID == submissionID {
			submission.Status = status
			submission.Note = note
			submission.ReviewedAt = &at
			store.submissions[key] = submission
			return nil
		}
	}
	return ErrSubmissionNotFound
}

func (store *memoryStore) Settlement(context.Context, uuid.UUID, uuid.UUID) (SettlementState, error) {
	return store.settlement, nil
}

type fakeObjects struct {
	info       ObjectInfo
	missing    bool
	presignErr error
	content    []byte
	written    map[string][]byte
}

func newFakeObjects() *fakeObjects {
	return &fakeObjects{info: ObjectInfo{Size: 2048, ContentType: "image/jpeg"}}
}

func (objects *fakeObjects) PresignUpload(_ context.Context, key, contentType string, _ int64, _ time.Duration) (string, error) {
	if objects.presignErr != nil {
		return "", objects.presignErr
	}
	return "https://bucket.example.com/" + key + "?type=" + contentType + "&signature=abc", nil
}

func (objects *fakeObjects) PresignDownload(_ context.Context, key string, _ time.Duration) (string, error) {
	return "https://bucket.example.com/" + key + "?signature=download", nil
}

func (objects *fakeObjects) Read(context.Context, string, int64) ([]byte, error) {
	if objects.content != nil {
		return objects.content, nil
	}
	return tinyJPEG(), nil
}

func (objects *fakeObjects) Write(_ context.Context, key, _ string, data []byte) error {
	if objects.written == nil {
		objects.written = map[string][]byte{}
	}
	objects.written[key] = data
	return nil
}

func tinyJPEG() []byte {
	var encoded bytes.Buffer
	if err := jpeg.Encode(&encoded, image.NewRGBA(image.Rect(0, 0, 8, 6)), nil); err != nil {
		panic(err)
	}
	return encoded.Bytes()
}

func (objects *fakeObjects) Stat(context.Context, string) (ObjectInfo, error) {
	if objects.missing {
		return ObjectInfo{}, errors.New("not found")
	}
	return objects.info, nil
}

type fakeVerifier struct{ verified bool }

func (verifier fakeVerifier) HasCompleted(context.Context, uuid.UUID) (bool, error) {
	return verifier.verified, nil
}

var (
	stayEndsOn  = time.Date(2026, 7, 10, 0, 0, 0, 0, time.UTC)
	checkoutDay = stayEndsOn.Add(CheckoutHourUTC * time.Hour)
	// 11:00 in New York on 10 July 2026 (daylight time) is 15:00 UTC.
	scheduledCheckout = stayEndsOn.Add(15 * time.Hour)
)

type harness struct {
	service *CashbackService
	store   *memoryStore
	objects *fakeObjects
	hostID  uuid.UUID
	guestID uuid.UUID
	booking uuid.UUID
}

func newHarness(verified bool) harness {
	hostID := uuid.New()
	store := newMemoryStore(hostID)
	objects := newFakeObjects()
	service := NewCashbackService(store, fakeVerifier{verified: verified}, objects)
	service.now = func() time.Time { return checkoutDay }
	return harness{
		service: service,
		objects: objects,
		store:   store,
		hostID:  hostID,
		guestID: uuid.New(),
		booking: uuid.New(),
	}
}

func (h harness) at(moment time.Time) {
	h.service.now = func() time.Time { return moment }
}

func (h harness) key(taskKey string) string {
	return photoKeyPrefix(h.booking, taskKey) + uuid.NewString() + ".jpg"
}

func (h harness) submit(t *testing.T, taskKey string) Submission {
	t.Helper()
	submission, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, taskKey, h.key(taskKey))
	if err != nil {
		t.Fatalf("SubmitPhoto(%s) error = %v", taskKey, err)
	}
	return submission
}

func (h harness) review(t *testing.T, submission Submission, decision Decision, note string) Submission {
	t.Helper()
	reviewed, err := h.service.Review(context.Background(), h.hostID, submission.ID, decision, note)
	if err != nil {
		t.Fatalf("Review() error = %v", err)
	}
	return reviewed
}

func TestUnverifiedGuestCannotSubmitPhotos(t *testing.T) {
	h := newHarness(false)
	_, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher"))
	if !errors.Is(err, ErrNotVerified) {
		t.Fatalf("error = %v", err)
	}
	if len(h.store.submissions) != 0 {
		t.Fatal("submission saved for unverified guest")
	}
}

func TestVerifiedGuestWithUnpaidBookingCannotSubmit(t *testing.T) {
	cases := map[string]BookingState{
		"payment pending":   {BookingStatus: "pending", PaymentStatus: "pending", PaymentIntentID: "pi_1"},
		"payment failed":    {BookingStatus: "pending", PaymentStatus: "failed", PaymentIntentID: "pi_1"},
		"booking cancelled": {BookingStatus: "cancelled", PaymentStatus: "succeeded", PaymentIntentID: "pi_1"},
		"no payment":        {BookingStatus: "confirmed"},
		"finished unpaid":   {BookingStatus: "completed"},
	}
	for name, state := range cases {
		t.Run(name, func(t *testing.T) {
			h := newHarness(true)
			h.store.state = state
			_, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher"))
			if !errors.Is(err, ErrBookingNotEarning) {
				t.Fatalf("error = %v", err)
			}
		})
	}
}

func TestSubmitPhotoRejectsBadInput(t *testing.T) {
	h := newHarness(true)
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "not_a_task", h.key("not_a_task")); !errors.Is(err, ErrUnknownTask) {
		t.Fatalf("unknown task error = %v", err)
	}
	otherBooking := photoKeyPrefix(uuid.New(), "run_dishwasher") + uuid.NewString() + ".jpg"
	otherTask := photoKeyPrefix(h.booking, "empty_fridge") + uuid.NewString() + ".jpg"
	traversal := photoKeyPrefix(h.booking, "run_dishwasher") + "../../secret.jpg"
	for name, key := range map[string]string{
		"another booking's key": otherBooking,
		"another task's key":    otherTask,
		"path traversal":        traversal,
		"external url":          "https://evil.example.com/a.jpg",
		"empty":                 "",
		"wrong extension":       photoKeyPrefix(h.booking, "run_dishwasher") + uuid.NewString() + ".exe",
	} {
		if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", key); !errors.Is(err, ErrInvalidPhotoKey) {
			t.Fatalf("%s: error = %v", name, err)
		}
	}
}

func TestSubmitPhotoRequiresTheFileToExistInStorage(t *testing.T) {
	h := newHarness(true)
	h.objects.missing = true
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher")); !errors.Is(err, ErrPhotoNotUploaded) {
		t.Fatalf("error = %v", err)
	}
	if len(h.store.submissions) != 0 {
		t.Fatal("submission saved without an uploaded file")
	}
}

func TestSubmitPhotoRejectsUploadedFilesThatBreakTheRules(t *testing.T) {
	cases := map[string]ObjectInfo{
		"too large":      {Size: maxPhotoBytes + 1, ContentType: "image/jpeg"},
		"empty":          {Size: 0, ContentType: "image/jpeg"},
		"not an image":   {Size: 100, ContentType: "application/pdf"},
		"html disguised": {Size: 100, ContentType: "text/html"},
	}
	for name, info := range cases {
		t.Run(name, func(t *testing.T) {
			h := newHarness(true)
			h.objects.info = info
			if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher")); !errors.Is(err, ErrPhotoRejected) {
				t.Fatalf("error = %v", err)
			}
		})
	}
}

func TestSubmitPhotoReturnsASignedViewingURLNotTheStorageKey(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	if !strings.Contains(submission.PhotoURL, "signature=download") {
		t.Fatalf("photo url = %q", submission.PhotoURL)
	}
	trip, _ := h.service.Trip(context.Background(), h.guestID, h.booking)
	if !strings.Contains(trip.Bundles[0].Tasks[0].PhotoURL, "signature=download") {
		t.Fatalf("trip photo url = %q", trip.Bundles[0].Tasks[0].PhotoURL)
	}
}

func TestRequestUploadIssuesATicketScopedToTheBookingAndTask(t *testing.T) {
	h := newHarness(true)
	ticket, err := h.service.RequestUpload(context.Background(), h.guestID, h.booking, "run_dishwasher", "image/png", 4096)
	if err != nil {
		t.Fatalf("RequestUpload() error = %v", err)
	}
	if !validPhotoKey(ticket.PhotoKey, h.booking, "run_dishwasher") || !strings.HasSuffix(ticket.PhotoKey, ".png") {
		t.Fatalf("key = %q", ticket.PhotoKey)
	}
	if ticket.ExpiresIn != 600 || ticket.MaxBytes != maxPhotoBytes || !strings.Contains(ticket.UploadURL, "type=image/png") {
		t.Fatalf("ticket = %+v", ticket)
	}
}

func TestRequestUploadValidatesTypeSizeTaskAndEligibility(t *testing.T) {
	ctx := context.Background()
	h := newHarness(true)
	for name, test := range map[string]struct {
		task, contentType string
		size              int64
		want              error
	}{
		"pdf":      {"run_dishwasher", "application/pdf", 100, ErrPhotoRejected},
		"svg":      {"run_dishwasher", "image/svg+xml", 100, ErrPhotoRejected},
		"zero":     {"run_dishwasher", "image/jpeg", 0, ErrPhotoRejected},
		"negative": {"run_dishwasher", "image/jpeg", -5, ErrPhotoRejected},
		"huge":     {"run_dishwasher", "image/jpeg", maxPhotoBytes + 1, ErrPhotoRejected},
		"bad task": {"nope", "image/jpeg", 100, ErrUnknownTask},
	} {
		if _, err := h.service.RequestUpload(ctx, h.guestID, h.booking, test.task, test.contentType, test.size); !errors.Is(err, test.want) {
			t.Fatalf("%s: error = %v", name, err)
		}
	}
	unverified := newHarness(false)
	if _, err := unverified.service.RequestUpload(ctx, unverified.guestID, unverified.booking, "run_dishwasher", "image/jpeg", 100); !errors.Is(err, ErrNotVerified) {
		t.Fatalf("unverified error = %v", err)
	}
	unpaid := newHarness(true)
	unpaid.store.state = BookingState{BookingStatus: "pending", PaymentStatus: "pending", PaymentIntentID: "pi_1"}
	if _, err := unpaid.service.RequestUpload(ctx, unpaid.guestID, unpaid.booking, "run_dishwasher", "image/jpeg", 100); !errors.Is(err, ErrBookingNotEarning) {
		t.Fatalf("unpaid error = %v", err)
	}
}

func TestUploadsDisabledWhenNoStorageIsConfigured(t *testing.T) {
	h := newHarness(true)
	h.service.objects = nil
	if _, err := h.service.RequestUpload(context.Background(), h.guestID, h.booking, "run_dishwasher", "image/jpeg", 100); !errors.Is(err, ErrUploadsDisabled) {
		t.Fatalf("request error = %v", err)
	}
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher")); !errors.Is(err, ErrUploadsDisabled) {
		t.Fatalf("submit error = %v", err)
	}
}

func TestStorageConfigFromLookup(t *testing.T) {
	lookup := func(values map[string]string) func(string) string {
		return func(key string) string { return values[key] }
	}
	if _, enabled, err := StorageConfigFromLookup(lookup(map[string]string{})); enabled || err != nil {
		t.Fatalf("empty: enabled = %v, err = %v", enabled, err)
	}
	if _, _, err := StorageConfigFromLookup(lookup(map[string]string{"S3_BUCKET": "b"})); err == nil {
		t.Fatal("partial config must be an error")
	}
	config, enabled, err := StorageConfigFromLookup(lookup(map[string]string{
		"S3_ENDPOINT": "https://storage.example.com", "S3_BUCKET": "b", "S3_ACCESS_KEY_ID": "id", "S3_SECRET_ACCESS_KEY": "secret",
	}))
	if err != nil || !enabled || config.Endpoint != "storage.example.com" || !config.UseSSL || config.Region != "auto" {
		t.Fatalf("config = %+v, enabled = %v, err = %v", config, enabled, err)
	}
}

func TestPhotoWindowRunsFromCheckoutUntilADayAfterCheckout(t *testing.T) {
	cases := map[string]struct {
		moment time.Time
		want   error
	}{
		"the night before checkout":      {stayEndsOn.Add(-time.Second), ErrPhotosBeforeCheckout},
		"the start of checkout day":      {stayEndsOn, ErrPhotosBeforeCheckout},
		"a second before checkout time":  {scheduledCheckout.Add(-time.Second), ErrPhotosBeforeCheckout},
		"at the listing's checkout time": {scheduledCheckout, nil},
		"just before the window closes":  {checkoutDay.Add(PhotoWindow - time.Second), nil},
		"as the window closes":           {checkoutDay.Add(PhotoWindow), ErrPhotoWindowClosed},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			h := newHarness(true)
			h.at(test.moment)
			_, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher"))
			if !errors.Is(err, test.want) {
				t.Fatalf("submit error = %v, want %v", err, test.want)
			}
			_, err = h.service.RequestUpload(context.Background(), h.guestID, h.booking, "empty_fridge", "image/jpeg", 100)
			if !errors.Is(err, test.want) {
				t.Fatalf("upload error = %v, want %v", err, test.want)
			}
		})
	}
}

func TestHostRejectionIsFinal(t *testing.T) {
	h := newHarness(true)
	dark := h.submit(t, "towels_in_hamper")
	if reviewed := h.review(t, dark, DecisionReject, "Towels still on the floor"); reviewed.Status != TaskRejected {
		t.Fatalf("status = %s", reviewed.Status)
	}
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "towels_in_hamper", h.key("towels_in_hamper")); !errors.Is(err, ErrSubmissionLocked) {
		t.Fatalf("resubmit error = %v", err)
	}
}

func TestHostCannotReviewOnceTheBookingIsDueToSettle(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	h.at(checkoutDay.Add(SettlementDelay))
	if _, err := h.service.Review(context.Background(), h.hostID, submission.ID, DecisionReject, "Too late"); !errors.Is(err, ErrReviewClosed) {
		t.Fatalf("error = %v", err)
	}
	pending, err := h.service.PendingForHost(context.Background(), h.hostID)
	if err != nil || len(pending) != 0 {
		t.Fatalf("pending = %+v, err = %v", pending, err)
	}
}

func TestSettlementBecomesDueExactlyWhenReviewCloses(t *testing.T) {
	settlesAt := ScheduleFor(stayEndsOn).SettlesAt
	if got := LatestSettleableEndsOn(settlesAt.Add(-time.Second)); !got.Before(stayEndsOn) {
		t.Fatalf("due before review closed: %s", got)
	}
	if got := LatestSettleableEndsOn(settlesAt); !got.Equal(stayEndsOn) {
		t.Fatalf("not due when review closed: %s", got)
	}
}

func TestEachAcceptedPhotoEarnsItsShareOfTheBundleUpToTheCap(t *testing.T) {
	kitchen := []string{"run_dishwasher", "empty_fridge", "wipe_counters"}
	everything := append([]string{"strip_beds", "towels_in_hamper", "take_out_trash", "lights_thermostat"}, kitchen...)
	cases := map[string]struct {
		keys []string
		paid int
		want int
	}{
		"nothing submitted":           {nil, 60000, 0},
		"two of three kitchen photos": {kitchen[:2], 60000, 3333},
		"one full bundle":             {kitchen, 60000, 5000},
		"all bundles on a long stay":  {everything, 60000, 15000},
		"all bundles on a cheap stay": {everything, 10000, 2500},
		"cap rounds down":             {everything, 10003, 2500},
	}
	for name, test := range cases {
		t.Run(name, func(t *testing.T) {
			if got := EarnableCents(chores.DefaultPlan(), test.keys, test.paid); got != test.want {
				t.Fatalf("cents = %d, want %d", got, test.want)
			}
		})
	}
}

func TestSilenceCountsTowardCashbackAndRejectionDoesNot(t *testing.T) {
	h := newHarness(true)
	h.submit(t, "strip_beds")
	h.submit(t, "towels_in_hamper")
	h.submit(t, "take_out_trash")
	h.review(t, h.submit(t, "lights_thermostat"), DecisionReject, "Thermostat left at 65")
	trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
	if err != nil || trip.ExpectedCents != 7500 || trip.EarnedCents != 0 || trip.CapCents != 15000 {
		t.Fatalf("trip = %+v, err = %v", trip, err)
	}
	if trip.Bundles[2].Status != TaskRejected {
		t.Fatalf("lock up status = %s", trip.Bundles[2].Status)
	}
}

func TestTripShowsMoneyOnlyOnceSettlementRefundedIt(t *testing.T) {
	h := newHarness(true)
	h.store.settlement = SettlementState{Status: "awaiting_host", RefundedCents: 10000}
	trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
	if err != nil || trip.EarnedCents != 10000 || trip.SettlementStatus != "awaiting_host" {
		t.Fatalf("trip = %+v, err = %v", trip, err)
	}
}

func TestPhotoCannotBeReplacedWhileWaitingOrApproved(t *testing.T) {
	h := newHarness(true)
	waiting := h.submit(t, "run_dishwasher")
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher")); !errors.Is(err, ErrSubmissionLocked) {
		t.Fatalf("waiting error = %v", err)
	}
	h.review(t, waiting, DecisionApprove, "")
	if _, err := h.service.SubmitPhoto(context.Background(), h.guestID, h.booking, "run_dishwasher", h.key("run_dishwasher")); !errors.Is(err, ErrSubmissionLocked) {
		t.Fatalf("approved error = %v", err)
	}
}

func TestOnlyTheListingHostCanReview(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	_, err := h.service.Review(context.Background(), uuid.New(), submission.ID, DecisionApprove, "")
	if !errors.Is(err, ErrNotHost) {
		t.Fatalf("error = %v", err)
	}
}

func TestGuestCannotApproveTheirOwnPhoto(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	_, err := h.service.Review(context.Background(), h.guestID, submission.ID, DecisionApprove, "")
	if !errors.Is(err, ErrNotHost) {
		t.Fatalf("error = %v", err)
	}
	if h.store.submissions["run_dishwasher"].Status != TaskChecking {
		t.Fatal("guest self-approval changed the photo")
	}
}

func TestReviewRejectsAlreadyReviewedSubmission(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	h.review(t, submission, DecisionApprove, "")
	_, err := h.service.Review(context.Background(), h.hostID, submission.ID, DecisionApprove, "")
	if !errors.Is(err, ErrNotAwaitingReview) {
		t.Fatalf("error = %v", err)
	}
}

func TestReviewValidatesDecision(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	if _, err := h.service.Review(context.Background(), h.hostID, submission.ID, "maybe", ""); !errors.Is(err, ErrInvalidDecision) {
		t.Fatalf("decision error = %v", err)
	}
	if _, err := h.service.Review(context.Background(), h.hostID, submission.ID, DecisionReject, "  "); !errors.Is(err, ErrRejectNeedsNote) {
		t.Fatalf("note error = %v", err)
	}
}

func TestTripShowsStatusesAndGatesEarning(t *testing.T) {
	h := newHarness(false)
	trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
	if err != nil || trip.Verified || trip.CanEarn || len(trip.Bundles) != 3 {
		t.Fatalf("trip = %+v, err = %v", trip, err)
	}
	for _, bundle := range trip.Bundles {
		if bundle.Status != TaskTodo || bundle.AmountCents != 5000 {
			t.Fatalf("bundle = %+v", bundle)
		}
	}

	h = newHarness(true)
	h.submit(t, "run_dishwasher")
	trip, _ = h.service.Trip(context.Background(), h.guestID, h.booking)
	if !trip.CanEarn || trip.Bundles[0].Status != TaskChecking {
		t.Fatalf("trip = %+v", trip)
	}
}

func TestTripExposesSubmissionIDsSoHostsCanReview(t *testing.T) {
	h := newHarness(true)
	submission := h.submit(t, "run_dishwasher")
	trip, err := h.service.Trip(context.Background(), h.guestID, h.booking)
	if err != nil {
		t.Fatal(err)
	}
	task := trip.Bundles[0].Tasks[0]
	if task.SubmissionID == nil || *task.SubmissionID != submission.ID {
		t.Fatalf("submission id = %v, want %v", task.SubmissionID, submission.ID)
	}
	if trip.Bundles[0].Tasks[1].SubmissionID != nil {
		t.Fatal("task without a photo must not expose a submission id")
	}
}

func TestHostTripShowsPhotosToTheListingHostOnly(t *testing.T) {
	h := newHarness(true)
	h.store.guestID = h.guestID
	h.submit(t, "run_dishwasher")
	trip, err := h.service.HostTrip(context.Background(), h.hostID, h.booking)
	if err != nil || trip.GuestID != h.guestID || trip.ListingTitle != "Emerald Escape" || trip.Bundles[0].Tasks[0].Status != TaskChecking {
		t.Fatalf("trip = %+v, err = %v", trip, err)
	}
	if _, err := h.service.HostTrip(context.Background(), uuid.New(), h.booking); !errors.Is(err, ErrBookingNotFound) {
		t.Fatalf("stranger error = %v", err)
	}
}

func TestPendingForHostListsOnlyPhotosWaitingForReview(t *testing.T) {
	h := newHarness(true)
	waiting := h.submit(t, "run_dishwasher")
	approved := h.submit(t, "empty_fridge")
	h.review(t, approved, DecisionApprove, "")
	pending, err := h.service.PendingForHost(context.Background(), h.hostID)
	if err != nil || len(pending) != 1 || pending[0].Submission.ID != waiting.ID || pending[0].TaskLabel != "Run the dishwasher" {
		t.Fatalf("pending = %+v, err = %v", pending, err)
	}
	other, err := h.service.PendingForHost(context.Background(), uuid.New())
	if err != nil || len(other) != 0 {
		t.Fatalf("other host pending = %+v, err = %v", other, err)
	}
}
