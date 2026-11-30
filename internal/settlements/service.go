package settlements

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"net/url"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/BetterGuests/BetterGuests-Server/internal/cashback"
	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/BetterGuests/BetterGuests-Server/internal/fees"
	"github.com/google/uuid"
)

const (
	defaultInterval = time.Hour
	minInterval     = time.Minute
	defaultBatch    = 50
	maxBatch        = 500
	payoutsPagePath = "/hosting/payouts"
)

const (
	reasonDisputed       = "the payment is disputed"
	reasonWrongCapture   = "the captured amount does not match the booking payment"
	reasonOutsideRefund  = "the payment was refunded outside settlement"
	reasonRefundFailed   = "the cashback refund failed"
	reasonRefundMismatch = "an earlier settlement refund has a different amount"
)

var (
	ErrOnboardingDisabled = errors.New("host payouts are not set up")
	ErrNotAdmin           = errors.New("not found")
	ErrNotBlocked         = errors.New("this payout is not blocked")
	ErrOwnBooking         = errors.New("someone else on the team has to retry a payout for your own booking")
	ErrCannotReverse      = errors.New("this payout cannot be taken back")
	ErrCannotResolve      = errors.New("this refund cannot be marked as sent")
	ErrNoteRequired       = errors.New("say how the money was sent, in 500 characters or fewer")
)

type SettlementService struct {
	store   Store
	gateway Gateway
	config  Config
	now     func() time.Time
	newID   func() uuid.UUID
}

func NewSettlementService(store Store, gateway Gateway, config Config) *SettlementService {
	return &SettlementService{store: store, gateway: gateway, config: config, now: time.Now, newID: uuid.New}
}

func ConfigFromEnv() (Config, error) {
	return configFromLookup(func(name string) string { return strings.TrimSpace(os.Getenv(name)) })
}

func configFromLookup(lookup func(string) string) (Config, error) {
	config := Config{Interval: defaultInterval, BatchSize: defaultBatch}
	if value := lookup("SETTLEMENT_ENABLED"); value != "" {
		enabled, err := strconv.ParseBool(value)
		if err != nil {
			return Config{}, errors.New("SETTLEMENT_ENABLED must be true or false")
		}
		config.Enabled = enabled
	}
	if value := lookup("SETTLEMENT_STARTS_ON"); value != "" {
		startsOn, err := time.Parse(time.DateOnly, value)
		if err != nil {
			return Config{}, errors.New("SETTLEMENT_STARTS_ON must be a date like 2026-12-01")
		}
		config.StartsOn = startsOn
	}
	if config.Enabled && config.StartsOn.IsZero() {
		return Config{}, errors.New("SETTLEMENT_STARTS_ON is required when settlement is enabled, so older stays are never paid out by surprise")
	}
	if value := lookup("SETTLEMENT_INTERVAL"); value != "" {
		interval, err := time.ParseDuration(value)
		if err != nil || interval < minInterval {
			return Config{}, fmt.Errorf("SETTLEMENT_INTERVAL must be a duration of at least %s", minInterval)
		}
		config.Interval = interval
	}
	if value := lookup("SETTLEMENT_BATCH"); value != "" {
		batch, err := strconv.Atoi(value)
		if err != nil || batch < 1 || batch > maxBatch {
			return Config{}, fmt.Errorf("SETTLEMENT_BATCH must be from 1 to %d", maxBatch)
		}
		config.BatchSize = batch
	}
	if value := lookup("PAYOUTS_WEB_URL"); value != "" {
		parsed, err := url.Parse(value)
		if err != nil || (parsed.Scheme != "https" && parsed.Hostname() != "localhost") || parsed.Host == "" {
			return Config{}, errors.New("PAYOUTS_WEB_URL must be an https address, or localhost")
		}
		config.WebURL = strings.TrimRight(value, "/")
	}
	return config, nil
}

func (service *SettlementService) Run(ctx context.Context) {
	if !service.config.Enabled {
		slog.Warn("Settlement is off: no cashback refunds or host payouts will be sent")
		return
	}
	ticker := time.NewTicker(service.config.Interval)
	defer ticker.Stop()
	for {
		report, err := service.SettleDue(ctx)
		if err != nil {
			slog.Error("Settlement run", "error", err)
		} else if report.Due > 0 {
			slog.Info("Settlement run", "due", report.Due, "settled", report.Settled, "waiting", report.Waiting, "blocked", report.Blocked, "failed", report.Failed)
		}
		select {
		case <-ctx.Done():
			return
		case <-ticker.C:
		}
	}
}

func (service *SettlementService) SettleDue(ctx context.Context) (Report, error) {
	latest := cashback.LatestSettleableEndsOn(service.now())
	due, err := service.store.ListDue(ctx, service.config.StartsOn, latest, service.config.BatchSize)
	if err != nil {
		return Report{}, fmt.Errorf("list due settlements: %w", err)
	}
	report := Report{Due: len(due)}
	for _, booking := range due {
		if ctx.Err() != nil {
			return report, ctx.Err()
		}
		status, err := service.settle(ctx, booking)
		switch {
		case err != nil:
			report.Failed++
			slog.Error("Settle booking", "booking_id", booking.BookingID, "error", err)
		case status == StatusSettled:
			report.Settled++
		case status == StatusBlocked:
			report.Blocked++
			slog.Error("Settlement needs a person", "booking_id", booking.BookingID)
		default:
			report.Waiting++
		}
	}
	return report, nil
}

func (service *SettlementService) plan(due Due) (Settlement, error) {
	return planSettlement(due, service.newID)
}

func planSettlement(due Due, newID func() uuid.UUID) (Settlement, error) {
	if due.Saved != nil {
		return *due.Saved, nil
	}
	plan, err := chores.PlanForTerms(chores.Terms{Plan: due.ChorePlan, CleaningFeeCents: due.CleaningFeeCents})
	if err != nil {
		return Settlement{}, err
	}
	stay := due.AmountCents - due.GuestFeeCents
	kept := max(stay-due.AdjustmentCents, 0)
	earned := cashback.ReturnableCents(plan, due.AcceptedTaskKeys, kept, due.CleaningFeeCents)
	total := max(earned, due.EarlierRefundCents)
	fee := fees.HostShare(platformFeeBaseCents(kept, total, due.CleaningFeeCents))
	return Settlement{
		ID:             newID(),
		BookingID:      due.BookingID,
		GuestID:        due.GuestID,
		HostID:         due.HostID,
		FeeCents:       fee,
		CashbackCents:  total,
		RefundDueCents: total - due.EarlierRefundCents,
		PayoutCents:    max(kept-fee-total, 0),
	}, nil
}

func platformFeeBaseCents(keptCents, returnedCents, cleaningFeeCents int) int {
	if cleaningFeeCents > 0 {
		return keptCents - returnedCents
	}
	return keptCents
}

func blockReason(due Due, settlement Settlement, charge Charge) string {
	switch {
	case charge.Disputed:
		return reasonDisputed
	case charge.CapturedCents != due.AmountCents:
		return reasonWrongCapture
	case charge.SettlementRefundDead && !due.RefundReturned:
		return reasonRefundFailed
	case charge.RefundedCents-charge.SettlementRefundCents > due.EarlierRefundCents+due.AdjustmentCents:
		return reasonOutsideRefund
	case charge.SettlementRefundID != "" && charge.SettlementRefundCents != settlement.RefundDueCents:
		return reasonRefundMismatch
	}
	return ""
}

func (service *SettlementService) settle(ctx context.Context, due Due) (Status, error) {
	charge, err := service.gateway.Charge(ctx, due.PaymentIntentID, due.BookingID)
	if err != nil {
		return "", fmt.Errorf("read charge: %w", err)
	}
	settlement, err := service.plan(due)
	if err != nil {
		return "", err
	}
	if reason := blockReason(due, settlement, charge); reason != "" {
		return service.record(ctx, settlement, StatusBlocked, reason)
	}
	if _, err := service.record(ctx, settlement, StatusProcessing, ""); err != nil {
		return "", err
	}

	if settlement.RefundDueCents > 0 && settlement.RefundID == "" {
		settlement.RefundID = charge.SettlementRefundID
		if settlement.RefundID == "" {
			settlement.RefundID, err = service.gateway.Refund(ctx, RefundRequest{
				BookingID:       due.BookingID,
				PaymentIntentID: due.PaymentIntentID,
				AmountCents:     settlement.RefundDueCents,
			})
			if err != nil {
				return "", fmt.Errorf("refund cashback: %w", err)
			}
		}
		if _, err := service.record(ctx, settlement, StatusProcessing, ""); err != nil {
			return "", err
		}
	}

	if settlement.PayoutCents > 0 && settlement.TransferID == "" {
		transferID, found, err := service.gateway.FindTransfer(ctx, due.BookingID)
		if err != nil {
			return "", fmt.Errorf("look up transfer: %w", err)
		}
		if !found {
			ready, err := service.hostReady(ctx, due.HostAccountID)
			if err != nil {
				return "", err
			}
			if !ready {
				return service.record(ctx, settlement, StatusAwaitingHost, "")
			}
			transferID, err = service.gateway.Transfer(ctx, TransferRequest{
				BookingID:   due.BookingID,
				ChargeID:    charge.ID,
				Destination: due.HostAccountID,
				AmountCents: settlement.PayoutCents,
				Currency:    due.Currency,
			})
			if err != nil {
				return "", fmt.Errorf("pay host: %w", err)
			}
		}
		settlement.TransferID = transferID
	}
	return service.record(ctx, settlement, StatusSettled, "")
}

func (service *SettlementService) hostReady(ctx context.Context, accountID string) (bool, error) {
	if accountID == "" {
		return false, nil
	}
	ready, err := service.gateway.TransfersActive(ctx, accountID)
	if err != nil {
		return false, fmt.Errorf("check host account: %w", err)
	}
	return ready, nil
}

func (service *SettlementService) record(ctx context.Context, settlement Settlement, status Status, reason string) (Status, error) {
	settlement.Status = status
	settlement.Reason = reason
	if err := service.store.Save(ctx, settlement); err != nil {
		return "", fmt.Errorf("record settlement: %w", err)
	}
	return status, nil
}

type PayoutService struct {
	accounts  AccountStore
	onboarder Onboarder
	emails    ContactEmails
	config    Config
	money     MoneyReader
	stays     StayReader
	now       func() time.Time
}

func NewPayoutService(accounts AccountStore, onboarder Onboarder, emails ContactEmails, config Config) *PayoutService {
	return &PayoutService{accounts: accounts, onboarder: onboarder, emails: emails, config: config, now: time.Now}
}

func (service *PayoutService) WithMoney(money MoneyReader) *PayoutService {
	service.money = money
	return service
}

func (service *PayoutService) WithStays(stays StayReader) *PayoutService {
	service.stays = stays
	return service
}

func (service *PayoutService) Activity(ctx context.Context, hostID uuid.UUID) (PayoutActivity, error) {
	months := trailingMonths(service.now(), activityMonths)
	empty := PayoutActivity{
		Currency: payoutCurrency,
		Months:   emptyMonths(months),
		Earnings: emptyEarnings(months),
		Recent:   []BankPayout{},
		Stays:    []PendingStay{},
		Schedule: PayoutSchedule{WeeklyDays: []string{}, MonthlyDays: []int{}},
	}
	accountID, found, err := service.accounts.HostAccount(ctx, hostID)
	if err != nil {
		return PayoutActivity{}, err
	}
	if err := service.addUnsentStays(ctx, hostID, &empty); err != nil {
		return PayoutActivity{}, err
	}
	if err := service.addEarnings(ctx, hostID, months, empty.Earnings); err != nil {
		return PayoutActivity{}, err
	}
	if !found {
		return empty, nil
	}
	money, err := service.money.Money(ctx, accountID, months[0])
	if err != nil {
		return PayoutActivity{}, fmt.Errorf("read host money: %w", err)
	}
	return summarize(empty, money), nil
}

func (service *PayoutService) addUnsentStays(ctx context.Context, hostID uuid.UUID, activity *PayoutActivity) error {
	if !service.config.Enabled {
		return nil
	}
	now := service.now().UTC()
	unsent, err := service.stays.UnsentStays(ctx, hostID, service.config.StartsOn, now)
	if err != nil {
		return fmt.Errorf("list unsent stays: %w", err)
	}
	for _, stay := range unsent {
		schedule := cashback.ScheduleFor(stay.EndsOn)
		if stay.Due.Currency != payoutCurrency || now.Before(schedule.SettlesAt.Add(-cashback.SettlementDelay)) {
			continue
		}
		settlement, err := planSettlement(stay.Due, uuid.New)
		if err != nil {
			return fmt.Errorf("estimate payout for booking %s: %w", stay.Due.BookingID, err)
		}
		if settlement.PayoutCents <= 0 {
			continue
		}
		pending := PendingStay{
			BookingID:    stay.Due.BookingID,
			ListingTitle: stay.ListingTitle,
			EndsOn:       stay.EndsOn.Format(time.DateOnly),
			ReviewEndsOn: schedule.SettlesAt.UTC().Format(time.DateOnly),
			PayoutCents:  settlement.PayoutCents,
			State:        stayState(stay.Held, now, schedule.SettlesAt),
		}
		if pending.State != StayOnHold {
			activity.StaysCents += pending.PayoutCents
		}
		activity.Stays = append(activity.Stays, pending)
	}
	return nil
}

func (service *PayoutService) StayPayout(ctx context.Context, hostID, bookingID uuid.UUID) (*StayPayout, error) {
	stay, found, err := service.stays.HostStay(ctx, hostID, bookingID)
	if err != nil || !found {
		return nil, err
	}
	if !stay.Sent && !service.willSettle(stay.EndsOn) {
		return nil, nil
	}
	settlement, err := planSettlement(stay.Due, uuid.New)
	if err != nil {
		return nil, fmt.Errorf("work out payout for booking %s: %w", bookingID, err)
	}
	state, err := service.hostStayState(ctx, hostID, stay)
	if err != nil {
		return nil, err
	}
	payout := breakdown(stay.Due.AmountCents-stay.Due.GuestFeeCents, settlement)
	payout.CleaningFeeCents = stay.Due.CleaningFeeCents
	payout.BookingID = bookingID
	payout.Currency = stay.Due.Currency
	payout.State = state
	payout.ReviewEndsOn = cashback.ScheduleFor(stay.EndsOn).SettlesAt.UTC().Format(time.DateOnly)
	return &payout, nil
}

func (service *PayoutService) willSettle(endsOn time.Time) bool {
	return service.config.Enabled && !endsOn.Before(service.config.StartsOn)
}

func (service *PayoutService) hostStayState(ctx context.Context, hostID uuid.UUID, stay HostStay) (StayState, error) {
	if stay.Sent {
		return StaySent, nil
	}
	now := service.now().UTC()
	settlesAt := cashback.ScheduleFor(stay.EndsOn).SettlesAt
	if !stay.Held && now.Before(settlesAt.Add(-cashback.SettlementDelay)) {
		return StayUpcoming, nil
	}
	state := stayState(stay.Held, now, settlesAt)
	if state != StaySending {
		return state, nil
	}
	status, err := service.Status(ctx, hostID)
	if err != nil {
		return "", err
	}
	if !status.Ready {
		return StayAwaitingSetup, nil
	}
	return StaySending, nil
}

func breakdown(stayCents int, settlement Settlement) StayPayout {
	refunded := max(stayCents-settlement.FeeCents-settlement.CashbackCents-settlement.PayoutCents, 0)
	return StayPayout{
		StayCents:     stayCents,
		RefundedCents: refunded,
		FeeCents:      settlement.FeeCents,
		CashbackCents: stayCents - refunded - settlement.FeeCents - settlement.PayoutCents,
		PayoutCents:   settlement.PayoutCents,
	}
}

func (service *PayoutService) addEarnings(ctx context.Context, hostID uuid.UUID, months []time.Time, earnings []MonthEarned) error {
	now := service.now().UTC()
	stays, err := service.stays.EarnedStays(ctx, hostID, months[0], now)
	if err != nil {
		return fmt.Errorf("list earned stays: %w", err)
	}
	monthIndex := make(map[string]int, len(earnings))
	for index, month := range earnings {
		monthIndex[month.Month] = index
	}
	for _, stay := range stays {
		index, shown := monthIndex[stay.EndsOn.Format(activityMonth)]
		if !shown || stay.Due.Currency != payoutCurrency || !service.hasEarned(stay, now) {
			continue
		}
		settlement, err := planSettlement(stay.Due, uuid.New)
		if err != nil {
			return fmt.Errorf("work out earnings for booking %s: %w", stay.Due.BookingID, err)
		}
		lines := breakdown(stay.Due.AmountCents-stay.Due.GuestFeeCents, settlement)
		earnings[index].RevenueCents += lines.StayCents - lines.RefundedCents
		earnings[index].FeeCents += lines.FeeCents
		earnings[index].CashbackCents += lines.CashbackCents
		earnings[index].EarnedCents += lines.PayoutCents
	}
	return nil
}

func (service *PayoutService) hasEarned(stay HostStay, now time.Time) bool {
	if stay.Sent {
		return true
	}
	checkout := cashback.ScheduleFor(stay.EndsOn).SettlesAt.Add(-cashback.SettlementDelay)
	return !stay.Held && service.willSettle(stay.EndsOn) && !now.Before(checkout)
}

func emptyEarnings(months []time.Time) []MonthEarned {
	empty := make([]MonthEarned, len(months))
	for index, month := range months {
		empty[index] = MonthEarned{Month: month.Format(activityMonth)}
	}
	return empty
}

func stayState(held bool, now, settlesAt time.Time) StayState {
	switch {
	case held:
		return StayOnHold
	case now.Before(settlesAt):
		return StayInReview
	}
	return StaySending
}

func trailingMonths(now time.Time, count int) []time.Time {
	current := time.Date(now.UTC().Year(), now.UTC().Month(), 1, 0, 0, 0, 0, time.UTC)
	months := make([]time.Time, count)
	for index := range months {
		months[index] = current.AddDate(0, index-count+1, 0)
	}
	return months
}

func emptyMonths(months []time.Time) []MonthSent {
	empty := make([]MonthSent, len(months))
	for index, month := range months {
		empty[index] = MonthSent{Month: month.Format(activityMonth)}
	}
	return empty
}

func summarize(activity PayoutActivity, money HostMoney) PayoutActivity {
	activity.HasAccount = true
	activity.AvailableCents = money.AvailableCents
	activity.ClearingCents = money.ClearingCents
	activity.Bank = money.Bank
	activity.Schedule = money.Schedule

	monthIndex := make(map[string]int, len(activity.Months))
	for index, month := range activity.Months {
		monthIndex[month.Month] = index
	}
	for _, payout := range money.Payouts {
		switch payout.Status {
		case PayoutPending, PayoutInTransit:
			activity.OnTheWayCents += payout.AmountCents
		case PayoutPaid:
			if index, ok := monthIndex[monthOf(payout.ArrivesOn)]; ok {
				activity.Months[index].SentCents += payout.AmountCents
				activity.SentCents += payout.AmountCents
			}
		}
	}

	recent := slices.Clone(money.Payouts)
	slices.SortStableFunc(recent, func(first, second BankPayout) int {
		return strings.Compare(second.ArrivesOn, first.ArrivesOn)
	})
	activity.Recent = append(activity.Recent, recent[:min(len(recent), maxRecentShown)]...)
	return activity
}

func monthOf(day string) string {
	return day[:min(len(day), len(activityMonth))]
}

func (service *PayoutService) Status(ctx context.Context, hostID uuid.UUID) (PayoutStatus, error) {
	status := PayoutStatus{FeePercent: fees.PercentOfStay, FeeFixedCents: fees.FixedCents}
	accountID, found, err := service.accounts.HostAccount(ctx, hostID)
	if err != nil || !found {
		return status, err
	}
	status.HasAccount = true
	status.Ready, err = service.onboarder.TransfersActive(ctx, accountID)
	if err != nil {
		return PayoutStatus{}, fmt.Errorf("check host account: %w", err)
	}
	return status, nil
}

func (service *PayoutService) StartOnboarding(ctx context.Context, hostID uuid.UUID) (string, error) {
	if service.config.WebURL == "" {
		return "", ErrOnboardingDisabled
	}
	accountID, found, err := service.accounts.HostAccount(ctx, hostID)
	if err != nil {
		return "", err
	}
	if !found {
		email, err := service.emails.VerifiedEmail(ctx, hostID)
		if err != nil {
			return "", fmt.Errorf("find host contact email: %w", err)
		}
		created, err := service.onboarder.CreateAccount(ctx, hostID, email)
		if err != nil {
			return "", fmt.Errorf("create host account: %w", err)
		}
		accountID, err = service.accounts.SaveHostAccount(ctx, hostID, created)
		if err != nil {
			return "", err
		}
	}
	page := service.config.WebURL + payoutsPagePath
	link, err := service.onboarder.OnboardingLink(ctx, accountID, page, page+"?refresh=1")
	if err != nil {
		return "", fmt.Errorf("create onboarding link: %w", err)
	}
	return link, nil
}

type SettlementReviewService struct {
	store    ReviewStore
	reverser Reverser
}

func NewSettlementReviewService(store ReviewStore, reverser Reverser) *SettlementReviewService {
	return &SettlementReviewService{store: store, reverser: reverser}
}

func (service *SettlementReviewService) Disputes(ctx context.Context, adminID uuid.UUID) ([]PaymentDispute, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	return service.store.ListDisputes(ctx, adminID, "", maxListedBlocked)
}

func (service *SettlementReviewService) Reverse(ctx context.Context, adminID uuid.UUID, disputeID string) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	if disputeID == "" {
		return ErrCannotReverse
	}
	found, err := service.store.ListDisputes(ctx, adminID, disputeID, 1)
	if err != nil {
		return err
	}
	if len(found) != 1 || !found[0].CanReverse {
		return ErrCannotReverse
	}
	reversalID, err := service.reverser.Reverse(ctx, ReversalRequest{
		DisputeID:   disputeID,
		TransferID:  found[0].TransferID,
		AmountCents: found[0].ReversibleCents,
	})
	if err != nil {
		return fmt.Errorf("reverse transfer: %w", err)
	}
	recorded, err := service.store.RecordReversal(ctx, adminID, disputeID, reversalID, found[0].ReversibleCents)
	if err != nil {
		return err
	}
	if !recorded {
		return ErrCannotReverse
	}
	slog.Info("Disputed payout taken back", "dispute_id", disputeID, "reversal_id", reversalID, "admin_id", adminID)
	return nil
}

func (service *SettlementReviewService) Blocked(ctx context.Context, adminID uuid.UUID) ([]BlockedSettlement, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	return service.store.ListBlocked(ctx, adminID, maxListedBlocked)
}

func (service *SettlementReviewService) Retry(ctx context.Context, adminID, bookingID uuid.UUID) error {
	blocked, err := service.Blocked(ctx, adminID)
	if err != nil {
		return err
	}
	for _, item := range blocked {
		if item.BookingID == bookingID && !item.CanRetry {
			return ErrOwnBooking
		}
	}
	released, err := service.store.Retry(ctx, adminID, bookingID)
	if err != nil {
		return err
	}
	if !released {
		return ErrNotBlocked
	}
	slog.Info("Blocked settlement queued again", "booking_id", bookingID, "admin_id", adminID)
	return nil
}

func (service *SettlementReviewService) FailedRefunds(ctx context.Context, adminID uuid.UUID) ([]FailedRefund, error) {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return nil, err
	}
	return service.store.ListFailedRefunds(ctx, adminID, maxListedBlocked)
}

func (service *SettlementReviewService) ResolveFailedRefund(ctx context.Context, adminID uuid.UUID, refundID, note string) error {
	if err := service.requireAdmin(ctx, adminID); err != nil {
		return err
	}
	note = strings.TrimSpace(note)
	if note == "" || utf8.RuneCountInString(note) > maxResolutionNoteRunes || !utf8.ValidString(note) {
		return ErrNoteRequired
	}
	resolved, err := service.store.ResolveFailedRefund(ctx, adminID, refundID, note)
	if err != nil {
		return err
	}
	if !resolved {
		return ErrCannotResolve
	}
	slog.Info("Failed refund marked as sent", "refund_id", refundID, "admin_id", adminID)
	return nil
}

func (service *SettlementReviewService) requireAdmin(ctx context.Context, accountID uuid.UUID) error {
	admin, err := service.store.IsAdmin(ctx, accountID)
	if err != nil {
		return err
	}
	if !admin {
		return ErrNotAdmin
	}
	return nil
}
