package cashback

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/BetterGuests/BetterGuests-Server/internal/chores"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

// checkoutColumns reads when a stay ends in the listing's own time zone. Postgres
// applies daylight saving for the checkout date, so 11:00 in New York is 15:00 UTC
// in July and 16:00 UTC in January. It needs app.listings l and app.booking_stays s.
// A guest cannot read a listing that was unpublished after they booked; the
// checkout is then NULL and PhotoWindowFor falls back to the published deadline.
const checkoutColumns = `(b.ends_on + l.check_out_time) AT TIME ZONE l.time_zone, s.checked_out_at`

const (
	insufficientPrivilegeCode       = "42501"
	cleaningFeeNeedsChoreConstraint = "listings_cleaning_fee_needs_chore"
)

type PostgresCashbackStore struct{ DB *pgxpool.Pool }

func NewPostgresCashbackStore(pool *pgxpool.Pool) *PostgresCashbackStore {
	return &PostgresCashbackStore{DB: pool}
}

func (store *PostgresCashbackStore) BookingState(ctx context.Context, actingID, bookingID uuid.UUID) (BookingState, error) {
	state := BookingState{BookingID: bookingID}
	var scheduled *time.Time
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT b.status, COALESCE(p.stripe_payment_intent_id, ''), COALESCE(p.status, ''), COALESCE(p.amount_cents - p.guest_fee_cents, 0), b.ends_on,
			        b.cleaning_fee_cents,
			        COALESCE((SELECT c.refund_cents FROM app.booking_cancellations c WHERE c.booking_id = b.id), 0)
			        + COALESCE((SELECT r.refund_cents FROM app.stay_reports r WHERE r.booking_id = b.id), 0),
			        `+checkoutColumns+`
			 FROM app.bookings b
			 LEFT JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.payments p ON p.booking_id = b.id
			 LEFT JOIN app.booking_stays s ON s.booking_id = b.id
			 WHERE b.id = $1 AND b.guest_id = $2`,
			bookingID, actingID,
		).Scan(&state.BookingStatus, &state.PaymentIntentID, &state.PaymentStatus, &state.AmountCents, &state.EndsOn,
			&state.CleaningFeeCents, &state.AdjustmentCents, &scheduled, &state.Checkout.CheckedOutAt)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return BookingState{}, ErrBookingNotFound
	}
	if err != nil {
		return BookingState{}, fmt.Errorf("load booking state: %w", err)
	}
	if scheduled != nil {
		state.Checkout.ScheduledAt = *scheduled
	}
	return state, nil
}

func (store *PostgresCashbackStore) BookingTerms(ctx context.Context, actingID, bookingID uuid.UUID) (chores.Terms, error) {
	var terms chores.Terms
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT b.chore_plan, b.cleaning_fee_cents FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 WHERE b.id = $1 AND (b.guest_id = $2 OR l.host_id = $2)`,
			bookingID, actingID,
		).Scan(&terms.Plan, &terms.CleaningFeeCents)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return chores.Terms{}, ErrBookingNotFound
	}
	if err != nil {
		return chores.Terms{}, fmt.Errorf("load booking chores: %w", err)
	}
	return terms, nil
}

func (store *PostgresCashbackStore) ListingTerms(ctx context.Context, hostID, listingID uuid.UUID) (chores.Terms, error) {
	var terms chores.Terms
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT chore_plan, refundable_cleaning_fee_cents FROM app.listings WHERE id = $1 AND host_id = $2`, listingID, hostID,
		).Scan(&terms.Plan, &terms.CleaningFeeCents)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return chores.Terms{}, ErrListingNotFound
	}
	if err != nil {
		return chores.Terms{}, fmt.Errorf("load listing chores: %w", err)
	}
	return terms, nil
}

func (store *PostgresCashbackStore) SaveListingPlan(ctx context.Context, hostID, listingID uuid.UUID, plan []byte) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx,
			`UPDATE app.listings SET chore_plan = $3, updated_at = now() WHERE id = $1 AND host_id = $2`,
			listingID, hostID, string(plan))
		var pgError *pgconn.PgError
		if errors.As(err, &pgError) && pgError.ConstraintName == cleaningFeeNeedsChoreConstraint {
			return invalidPlan("%s", needsChoreMessage)
		}
		if err != nil {
			return fmt.Errorf("save listing chores: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrListingNotFound
		}
		return nil
	})
}

func (store *PostgresCashbackStore) SaveSubmission(ctx context.Context, submission Submission) (Submission, error) {
	var saved Submission
	err := db.WithUserTx(ctx, store.DB, submission.GuestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`INSERT INTO app.booking_task_submissions
			     (id, booking_id, guest_id, task_key, photo_url, status, created_at, updated_at)
			 VALUES ($1, $2, $3, $4, $5, 'checking', $6, $7)
			 ON CONFLICT (booking_id, task_key) DO UPDATE
			 SET photo_url = EXCLUDED.photo_url, status = 'checking', note = NULL,
			     reviewed_at = NULL, updated_at = EXCLUDED.updated_at
			 WHERE app.booking_task_submissions.status = 'retake'
			 RETURNING id, booking_id, guest_id, task_key, photo_url, status, COALESCE(note, ''), reviewed_at, created_at, updated_at`,
			submission.ID, submission.BookingID, submission.GuestID, submission.TaskKey, submission.PhotoURL,
			submission.CreatedAt, submission.UpdatedAt,
		).Scan(scanSubmission(&saved)...)
	})
	var pgError *pgconn.PgError
	if errors.Is(err, pgx.ErrNoRows) || (errors.As(err, &pgError) && pgError.Code == insufficientPrivilegeCode) {
		return Submission{}, ErrSubmissionLocked
	}
	if err != nil {
		return Submission{}, fmt.Errorf("save submission: %w", err)
	}
	return saved, nil
}

func (store *PostgresCashbackStore) ListSubmissions(ctx context.Context, actingID, bookingID uuid.UUID) ([]Submission, error) {
	var submissions []Submission
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT id, booking_id, guest_id, task_key, photo_url, status, COALESCE(note, ''), reviewed_at, created_at, updated_at
			 FROM app.booking_task_submissions WHERE booking_id = $1 ORDER BY created_at`,
			bookingID)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var submission Submission
			if err := rows.Scan(scanSubmission(&submission)...); err != nil {
				return err
			}
			submissions = append(submissions, submission)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list submissions: %w", err)
	}
	return submissions, nil
}

func (store *PostgresCashbackStore) ListRefunds(ctx context.Context, actingID, bookingID uuid.UUID) ([]Refund, error) {
	var refunds []Refund
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT id, booking_id, guest_id, bundle_key, amount_cents, status, COALESCE(stripe_refund_id, ''), created_at, updated_at
			 FROM app.booking_bundle_refunds WHERE booking_id = $1 ORDER BY created_at`,
			bookingID)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var refund Refund
			if err := rows.Scan(&refund.ID, &refund.BookingID, &refund.GuestID, &refund.BundleKey, &refund.AmountCents,
				&refund.Status, &refund.StripeRefundID, &refund.CreatedAt, &refund.UpdatedAt); err != nil {
				return err
			}
			refunds = append(refunds, refund)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list refunds: %w", err)
	}
	return refunds, nil
}

func (store *PostgresCashbackStore) HostBooking(ctx context.Context, hostID, bookingID uuid.UUID) (HostBooking, error) {
	booking := HostBooking{BookingID: bookingID}
	var scheduled *time.Time
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT b.guest_id, l.title, b.ends_on, COALESCE(p.amount_cents - p.guest_fee_cents, 0),
			        b.cleaning_fee_cents,
			        COALESCE((SELECT c.refund_cents FROM app.booking_cancellations c WHERE c.booking_id = b.id), 0)
			        + COALESCE((SELECT r.refund_cents FROM app.stay_reports r WHERE r.booking_id = b.id), 0),
			        `+checkoutColumns+`
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.payments p ON p.booking_id = b.id AND p.status = 'succeeded'
			 LEFT JOIN app.booking_stays s ON s.booking_id = b.id
			 WHERE b.id = $1 AND l.host_id = $2`,
			bookingID, hostID,
		).Scan(&booking.GuestID, &booking.ListingTitle, &booking.EndsOn, &booking.AmountCents,
			&booking.CleaningFeeCents, &booking.AdjustmentCents, &scheduled, &booking.Checkout.CheckedOutAt)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return HostBooking{}, ErrBookingNotFound
	}
	if err != nil {
		return HostBooking{}, fmt.Errorf("load host booking: %w", err)
	}
	if scheduled != nil {
		booking.Checkout.ScheduledAt = *scheduled
	}
	return booking, nil
}

func (store *PostgresCashbackStore) ListPendingForHost(ctx context.Context, hostID uuid.UUID, earliestEndsOn time.Time) ([]WaitingPhoto, error) {
	waiting := []WaitingPhoto{}
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT s.id, s.booking_id, s.guest_id, s.task_key, s.photo_url, s.status, COALESCE(s.note, ''), s.reviewed_at, s.created_at, s.updated_at,
			        l.title, COALESCE(gn.display_name, ''), b.starts_on, b.ends_on
			 FROM app.booking_task_submissions s
			 JOIN app.bookings b ON b.id = s.booking_id
			 JOIN app.listings l ON l.id = b.listing_id
			 LEFT JOIN app.account_names gn ON gn.account_id = s.guest_id
			 WHERE s.status = 'checking' AND l.host_id = $1 AND b.ends_on >= $2
			 ORDER BY s.created_at
			 LIMIT 200`,
			hostID, earliestEndsOn)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var photo WaitingPhoto
			fields := append(scanSubmission(&photo.Submission), &photo.ListingTitle, &photo.GuestName, &photo.StartsOn, &photo.EndsOn)
			if err := rows.Scan(fields...); err != nil {
				return err
			}
			waiting = append(waiting, photo)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list pending for host: %w", err)
	}
	return waiting, nil
}

func (store *PostgresCashbackStore) LoadReviewTarget(ctx context.Context, actingID, submissionID uuid.UUID) (ReviewTarget, error) {
	var target ReviewTarget
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT s.id, s.booking_id, s.guest_id, s.task_key, s.photo_url, s.status, COALESCE(s.note, ''), s.reviewed_at,
			        s.created_at, s.updated_at, l.host_id, b.ends_on
			 FROM app.booking_task_submissions s
			 JOIN app.bookings b ON b.id = s.booking_id
			 JOIN app.listings l ON l.id = b.listing_id
			 WHERE s.id = $1`,
			submissionID,
		).Scan(&target.Submission.ID, &target.Submission.BookingID, &target.Submission.GuestID, &target.Submission.TaskKey,
			&target.Submission.PhotoURL, &target.Submission.Status, &target.Submission.Note, &target.Submission.ReviewedAt,
			&target.Submission.CreatedAt, &target.Submission.UpdatedAt, &target.HostID, &target.EndsOn)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewTarget{}, ErrSubmissionNotFound
	}
	if err != nil {
		return ReviewTarget{}, fmt.Errorf("load review target: %w", err)
	}
	return target, nil
}

func (store *PostgresCashbackStore) ApplyReview(ctx context.Context, actingID, submissionID uuid.UUID, status TaskStatus, note string, reviewedAt time.Time) error {
	return db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx,
			`UPDATE app.booking_task_submissions
			 SET status = $2, note = NULLIF($3, ''), reviewed_at = $4, updated_at = $4
			 WHERE id = $1 AND status = 'checking'`,
			submissionID, string(status), note, reviewedAt)
		if err != nil {
			return fmt.Errorf("update submission: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrNotAwaitingReview
		}
		return nil
	})
}

func (store *PostgresCashbackStore) Settlement(ctx context.Context, actingID, bookingID uuid.UUID) (SettlementState, error) {
	var state SettlementState
	err := db.WithUserTx(ctx, store.DB, actingID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT status,
			        CASE WHEN refund_status = 'returned'
			                  OR (refund_status = 'succeeded' AND stripe_refund_id IS NOT NULL AND status <> 'blocked')
			             THEN refund_due_cents ELSE 0 END,
			        CASE WHEN refund_due_cents > 0 THEN refund_status ELSE '' END
			 FROM app.booking_settlements WHERE booking_id = $1`,
			bookingID,
		).Scan(&state.Status, &state.RefundedCents, &state.RefundStatus)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return SettlementState{}, nil
	}
	if err != nil {
		return SettlementState{}, fmt.Errorf("load settlement: %w", err)
	}
	return state, nil
}

func scanSubmission(submission *Submission) []any {
	return []any{&submission.ID, &submission.BookingID, &submission.GuestID, &submission.TaskKey, &submission.PhotoURL,
		&submission.Status, &submission.Note, &submission.ReviewedAt, &submission.CreatedAt, &submission.UpdatedAt}
}
