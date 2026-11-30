package payments

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgxpool"
)

type PostgresPaymentStore struct{ DB *pgxpool.Pool }

func NewPostgresPaymentStore(pool *pgxpool.Pool) *PostgresPaymentStore {
	return &PostgresPaymentStore{DB: pool}
}

func (store *PostgresPaymentStore) QuoteBooking(ctx context.Context, guestID, bookingID uuid.UUID) (Quote, error) {
	var quote Quote
	err := db.WithUserTx(ctx, store.DB, guestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT b.id, b.listing_id, l.host_id, b.status, (b.ends_on - b.starts_on), COALESCE(b.nightly_price_cents, l.nightly_price_cents, 0), b.cleaning_fee_cents, b.starts_on, l.time_zone,
			        COALESCE(b.stay_cents, (b.ends_on - b.starts_on) * COALESCE(b.nightly_price_cents, l.nightly_price_cents, 0)),
			        COALESCE(b.verification_level, '')
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id
			 WHERE b.id = $1 AND b.guest_id = $2`,
			bookingID, guestID,
		).Scan(&quote.BookingID, &quote.ListingID, &quote.HostID, &quote.BookingStatus, &quote.Nights, &quote.NightlyPriceCents, &quote.CleaningFeeCents, &quote.StartsOn, &quote.TimeZone, &quote.StayCents, &quote.VerificationLevel)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Quote{}, ErrBookingNotFound
	}
	if err != nil {
		return Quote{}, fmt.Errorf("quote booking: %w", err)
	}
	return quote, nil
}

func (store *PostgresPaymentStore) ExistingPayment(ctx context.Context, guestID, bookingID uuid.UUID) (Payment, bool, error) {
	var payment Payment
	err := db.WithUserTx(ctx, store.DB, guestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT id, booking_id, guest_id, stripe_payment_intent_id, amount_cents, currency, status, created_at, updated_at
			 FROM app.payments WHERE booking_id = $1 AND guest_id = $2`,
			bookingID, guestID,
		).Scan(&payment.ID, &payment.BookingID, &payment.GuestID, &payment.StripePaymentIntentID,
			&payment.AmountCents, &payment.Currency, &payment.Status, &payment.CreatedAt, &payment.UpdatedAt)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Payment{}, false, nil
	}
	if err != nil {
		return Payment{}, false, fmt.Errorf("select payment: %w", err)
	}
	return payment, true, nil
}

func (store *PostgresPaymentStore) CreatePayment(ctx context.Context, payment Payment) error {
	return db.WithUserTx(ctx, store.DB, payment.GuestID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx,
			`INSERT INTO app.payments (id, booking_id, guest_id, host_id, stripe_payment_intent_id, amount_cents, guest_fee_cents, currency, status, created_at, updated_at)
			 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
			 ON CONFLICT (booking_id) DO UPDATE
			 SET stripe_payment_intent_id = EXCLUDED.stripe_payment_intent_id,
			     amount_cents = EXCLUDED.amount_cents,
			     guest_fee_cents = EXCLUDED.guest_fee_cents,
			     status = 'pending',
			     last_event_at = NULL,
			     updated_at = EXCLUDED.updated_at
			 WHERE app.payments.status <> 'succeeded'`,
			payment.ID, payment.BookingID, payment.GuestID, payment.HostID, payment.StripePaymentIntentID,
			payment.AmountCents, payment.GuestFeeCents, payment.Currency, string(payment.Status), payment.CreatedAt, payment.UpdatedAt)
		if err != nil {
			return fmt.Errorf("insert payment: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrAlreadyPaid
		}
		return nil
	})
}

func (store *PostgresPaymentStore) ChargeStranded(ctx context.Context, guestID, bookingID uuid.UUID, intentID string) (bool, error) {
	var stranded bool
	err := db.WithUserTx(ctx, store.DB, guestID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT EXISTS (
			     SELECT 1 FROM app.payments p
			     JOIN app.bookings b ON b.id = p.booking_id
			     WHERE p.booking_id = $1 AND p.guest_id = $2 AND p.stripe_payment_intent_id = $3
			       AND p.status = 'succeeded' AND b.status IN ('cancelled', 'declined')
			       AND NOT EXISTS (SELECT 1 FROM app.booking_cancellations c
			                       WHERE c.booking_id = b.id AND c.amount_cents > 0))`,
			bookingID, guestID, intentID).Scan(&stranded)
	})
	if err != nil {
		return false, fmt.Errorf("check for a stranded charge: %w", err)
	}
	return stranded, nil
}

func (store *PostgresPaymentStore) RecordDispute(ctx context.Context, dispute Dispute, occurredAt time.Time) (bool, error) {
	var matched bool
	err := store.DB.QueryRow(ctx,
		`SELECT app.record_payment_dispute($1, $2, $3, $4, $5, $6)`,
		dispute.ID, dispute.IntentID, dispute.Status, dispute.AmountCents, dispute.Reason, occurredAt,
	).Scan(&matched)
	if err != nil {
		return false, fmt.Errorf("record dispute: %w", err)
	}
	return matched, nil
}

func (store *PostgresPaymentStore) RecordRefund(ctx context.Context, notice RefundNotice) (bool, error) {
	var matched bool
	err := store.DB.QueryRow(ctx,
		`SELECT app.record_refund_event($1, $2, $3, $4, $5)`,
		notice.ID, notice.IntentID, notice.Status, notice.AmountCents, notice.Source,
	).Scan(&matched)
	if err != nil {
		return false, fmt.Errorf("record refund: %w", err)
	}
	return matched, nil
}

func (store *PostgresPaymentStore) RefundsToCheck(ctx context.Context, limit int) ([]SentRefund, error) {
	rows, err := store.DB.Query(ctx,
		`SELECT refund_id, payment_intent_id, source FROM app.refunds_to_check($1)`, limit)
	if err != nil {
		return nil, fmt.Errorf("query refunds to check: %w", err)
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (SentRefund, error) {
		var sent SentRefund
		err := row.Scan(&sent.ID, &sent.IntentID, &sent.Source)
		return sent, err
	})
}

func (store *PostgresPaymentStore) MarkRefundChecked(ctx context.Context, refundID string) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.mark_refund_checked($1)`, refundID); err != nil {
		return fmt.Errorf("mark refund checked: %w", err)
	}
	return nil
}

func (store *PostgresPaymentStore) UnconfirmedPayments(ctx context.Context, limit int) ([]UnconfirmedPayment, error) {
	rows, err := store.DB.Query(ctx,
		`SELECT booking_id, guest_id, payment_intent_id, status FROM app.unconfirmed_payments($1)`, limit)
	if err != nil {
		return nil, fmt.Errorf("query unconfirmed payments: %w", err)
	}
	return pgx.CollectRows(rows, func(row pgx.CollectableRow) (UnconfirmedPayment, error) {
		var payment UnconfirmedPayment
		err := row.Scan(&payment.BookingID, &payment.GuestID, &payment.IntentID, &payment.Status)
		return payment, err
	})
}

func (store *PostgresPaymentStore) MarkPaymentRechecked(ctx context.Context, intentID string) error {
	if _, err := store.DB.Exec(ctx, `SELECT app.mark_payment_rechecked($1)`, intentID); err != nil {
		return fmt.Errorf("mark payment rechecked: %w", err)
	}
	return nil
}

func (store *PostgresPaymentStore) ApplyOutcome(ctx context.Context, guestID uuid.UUID, intentID string, status Status, occurredAt time.Time) error {
	return db.WithUserTx(ctx, store.DB, guestID.String(), func(tx pgx.Tx) error {
		var bookingID uuid.UUID
		err := tx.QueryRow(ctx,
			`UPDATE app.payments
			 SET status = $3, last_event_at = $4, updated_at = now()
			 WHERE guest_id = $1 AND stripe_payment_intent_id = $2
			   AND status <> 'succeeded'
			   AND (last_event_at IS NULL OR last_event_at <= $4)
			 RETURNING booking_id`,
			guestID, intentID, string(status), occurredAt,
		).Scan(&bookingID)
		if errors.Is(err, pgx.ErrNoRows) {
			var exists bool
			if err := tx.QueryRow(ctx,
				`SELECT EXISTS (SELECT 1 FROM app.payments WHERE guest_id = $1 AND stripe_payment_intent_id = $2)`,
				guestID, intentID).Scan(&exists); err != nil {
				return fmt.Errorf("look up payment: %w", err)
			}
			if !exists {
				return ErrPaymentNotFound
			}
			return nil
		}
		if err != nil {
			return fmt.Errorf("update payment: %w", err)
		}
		if status != StatusSucceeded {
			return nil
		}
		if _, err := tx.Exec(ctx,
			`UPDATE app.bookings SET status = 'confirmed' WHERE id = $1 AND guest_id = $2 AND status = 'pending'`,
			bookingID, guestID); err != nil {
			return fmt.Errorf("confirm booking: %w", err)
		}
		return nil
	})
}

func (store *PostgresPaymentStore) HoldForBooking(ctx context.Context, actorID, bookingID uuid.UUID) (PaymentHold, bool, error) {
	var hold PaymentHold
	err := db.WithUserTx(ctx, store.DB, actorID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT guest_id, stripe_payment_intent_id, status FROM app.payments
			 WHERE booking_id = $1 AND (guest_id = $2 OR host_id = $2)`,
			bookingID, actorID).Scan(&hold.GuestID, &hold.IntentID, &hold.Status)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return PaymentHold{}, false, nil
	}
	if err != nil {
		return PaymentHold{}, false, fmt.Errorf("select payment hold: %w", err)
	}
	return hold, true, nil
}
