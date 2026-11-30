package settlements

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

type PostgresSettlementStore struct{ DB *pgxpool.Pool }

func NewPostgresSettlementStore(pool *pgxpool.Pool) *PostgresSettlementStore {
	return &PostgresSettlementStore{DB: pool}
}

func (store *PostgresSettlementStore) ListDue(ctx context.Context, earliestEndsOn, latestEndsOn time.Time, batchSize int) ([]Due, error) {
	rows, err := store.DB.Query(ctx,
		`SELECT booking_id, guest_id, host_id, payment_intent_id, amount_cents, currency, accepted_task_keys,
		        earlier_refund_cents, host_stripe_account_id, settlement_id, fee_cents, cashback_cents,
		        refund_due_cents, payout_cents, stripe_refund_id, stripe_transfer_id, adjustment_cents, guest_fee_cents,
		        app.settlement_chore_plan(booking_id), app.settlement_refund_returned(booking_id),
		        app.settlement_cleaning_fee(booking_id)
		 FROM app.bookings_due_for_settlement($1, $2, $3)`,
		earliestEndsOn, latestEndsOn, batchSize)
	if err != nil {
		return nil, fmt.Errorf("query due settlements: %w", err)
	}
	defer rows.Close()
	var due []Due
	for rows.Next() {
		var booking Due
		var settlementID *uuid.UUID
		var fee, total, refundDue, payout *int
		var refundID, transferID *string
		if err := rows.Scan(&booking.BookingID, &booking.GuestID, &booking.HostID, &booking.PaymentIntentID,
			&booking.AmountCents, &booking.Currency, &booking.AcceptedTaskKeys, &booking.EarlierRefundCents,
			&booking.HostAccountID, &settlementID, &fee, &total, &refundDue, &payout, &refundID, &transferID, &booking.AdjustmentCents, &booking.GuestFeeCents, &booking.ChorePlan, &booking.RefundReturned, &booking.CleaningFeeCents); err != nil {
			return nil, fmt.Errorf("scan due settlement: %w", err)
		}
		if settlementID != nil {
			booking.Saved = &Settlement{
				ID: *settlementID, BookingID: booking.BookingID, GuestID: booking.GuestID, HostID: booking.HostID,
				FeeCents: *fee, CashbackCents: *total, RefundDueCents: *refundDue, PayoutCents: *payout,
				RefundID: textOrEmpty(refundID), TransferID: textOrEmpty(transferID),
			}
		}
		due = append(due, booking)
	}
	if err := rows.Err(); err != nil {
		return nil, fmt.Errorf("read due settlements: %w", err)
	}
	return due, nil
}

const hostStaysQuery = `SELECT b.id, l.title, b.ends_on, p.guest_id, p.amount_cents, p.guest_fee_cents, p.currency,
			        ARRAY(
			            SELECT t.task_key FROM app.booking_task_submissions t
			            WHERE t.booking_id = b.id AND t.status IN ('checking', 'approved')
			        ),
			        COALESCE((
			            SELECT sum(f.amount_cents) FROM app.booking_bundle_refunds f
			            WHERE f.booking_id = b.id AND f.status = 'succeeded'
			        ), 0)::integer,
			        COALESCE(c.refund_cents, 0) + COALESCE(r.refund_cents, 0),
			        b.chore_plan, s.id, s.fee_cents, s.cashback_cents, s.refund_due_cents, s.payout_cents,
			        COALESCE(s.status = 'blocked', false)
			        OR COALESCE(c.refund_status = 'pending', false)
			        OR (r.booking_id IS NOT NULL AND (r.status <> 'resolved' OR r.refund_status = 'pending'))
			        OR app.listing_taken_down(b.listing_id)
			        OR app.is_banned(p.host_id),
		        COALESCE(s.status = 'settled' OR s.stripe_transfer_id IS NOT NULL, false), b.cleaning_fee_cents
			 FROM app.bookings b
			 JOIN app.listings l ON l.id = b.listing_id AND l.host_id = $1
			 JOIN app.payments p ON p.booking_id = b.id AND p.host_id = $1 AND p.status = 'succeeded'
			 LEFT JOIN app.booking_settlements s ON s.booking_id = b.id
			 LEFT JOIN app.booking_cancellations c ON c.booking_id = b.id
			 LEFT JOIN app.stay_reports r ON r.booking_id = b.id
			`

func (store *PostgresSettlementStore) UnsentStays(ctx context.Context, hostID uuid.UUID, earliestEndsOn, latestEndsOn time.Time) ([]UnsentStay, error) {
	found, err := store.hostStays(ctx, hostID,
		` WHERE (
		       b.status IN ('confirmed', 'completed')
		       OR (b.status = 'cancelled' AND c.refund_cents < c.amount_cents)
		   )
		   AND b.ends_on BETWEEN $2 AND $3
		   AND (s.id IS NULL OR (s.status <> 'settled' AND s.stripe_transfer_id IS NULL))
		 ORDER BY b.ends_on, b.id`,
		earliestEndsOn, latestEndsOn)
	if err != nil {
		return nil, fmt.Errorf("list unsent stays: %w", err)
	}
	var stays []UnsentStay
	for _, stay := range found {
		stays = append(stays, stay.UnsentStay)
	}
	return stays, nil
}

func (store *PostgresSettlementStore) HostStay(ctx context.Context, hostID, bookingID uuid.UUID) (HostStay, bool, error) {
	found, err := store.hostStays(ctx, hostID,
		` WHERE b.id = $2 AND b.status IN ('confirmed', 'completed', 'cancelled')`, bookingID)
	if err != nil {
		return HostStay{}, false, fmt.Errorf("select host stay: %w", err)
	}
	if len(found) == 0 {
		return HostStay{}, false, nil
	}
	return found[0], true, nil
}

func (store *PostgresSettlementStore) EarnedStays(ctx context.Context, hostID uuid.UUID, earliestEndsOn, latestEndsOn time.Time) ([]HostStay, error) {
	stays, err := store.hostStays(ctx, hostID,
		` WHERE b.status IN ('confirmed', 'completed', 'cancelled') AND b.ends_on BETWEEN $2 AND $3`,
		earliestEndsOn, latestEndsOn)
	if err != nil {
		return nil, fmt.Errorf("list earned stays: %w", err)
	}
	return stays, nil
}

func (store *PostgresSettlementStore) hostStays(ctx context.Context, hostID uuid.UUID, filter string, args ...any) ([]HostStay, error) {
	var stays []HostStay
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx, hostStaysQuery+filter, append([]any{hostID}, args...)...)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			stay := HostStay{UnsentStay: UnsentStay{Due: Due{HostID: hostID}}}
			var settlementID *uuid.UUID
			var fee, total, refundDue, payout *int
			if err := rows.Scan(&stay.Due.BookingID, &stay.ListingTitle, &stay.EndsOn, &stay.Due.GuestID,
				&stay.Due.AmountCents, &stay.Due.GuestFeeCents, &stay.Due.Currency, &stay.Due.AcceptedTaskKeys,
				&stay.Due.EarlierRefundCents, &stay.Due.AdjustmentCents, &stay.Due.ChorePlan, &settlementID,
				&fee, &total, &refundDue, &payout, &stay.Held, &stay.Sent, &stay.Due.CleaningFeeCents); err != nil {
				return err
			}
			if settlementID != nil {
				stay.Due.Saved = &Settlement{
					ID: *settlementID, BookingID: stay.Due.BookingID, GuestID: stay.Due.GuestID, HostID: hostID,
					FeeCents: *fee, CashbackCents: *total, RefundDueCents: *refundDue, PayoutCents: *payout,
				}
			}
			stays = append(stays, stay)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, err
	}
	return stays, nil
}

func (store *PostgresSettlementStore) Save(ctx context.Context, settlement Settlement) error {
	return db.WithUserTx(ctx, store.DB, settlement.HostID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx,
			`INSERT INTO app.booking_settlements
			     (id, booking_id, guest_id, host_id, fee_cents, cashback_cents, refund_due_cents, payout_cents,
			      stripe_refund_id, stripe_transfer_id, status, reason)
			 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NULLIF($9, ''), NULLIF($10, ''), $11, NULLIF($12, ''))
			 ON CONFLICT (booking_id) DO UPDATE
			 SET stripe_refund_id = COALESCE(app.booking_settlements.stripe_refund_id, EXCLUDED.stripe_refund_id),
			     stripe_transfer_id = COALESCE(app.booking_settlements.stripe_transfer_id, EXCLUDED.stripe_transfer_id),
			     status = EXCLUDED.status, reason = EXCLUDED.reason, updated_at = now()
			 WHERE app.booking_settlements.status <> 'settled'`,
			settlement.ID, settlement.BookingID, settlement.GuestID, settlement.HostID, settlement.FeeCents,
			settlement.CashbackCents, settlement.RefundDueCents, settlement.PayoutCents, settlement.RefundID,
			settlement.TransferID, string(settlement.Status), settlement.Reason)
		if err != nil {
			return fmt.Errorf("upsert settlement: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return errors.New("settlement is already settled")
		}
		return nil
	})
}

func (store *PostgresSettlementStore) HostAccount(ctx context.Context, hostID uuid.UUID) (string, bool, error) {
	var accountID string
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT stripe_account_id FROM app.host_payout_accounts WHERE account_id = $1`, hostID,
		).Scan(&accountID)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return "", false, nil
	}
	if err != nil {
		return "", false, fmt.Errorf("select host payout account: %w", err)
	}
	return accountID, true, nil
}

func (store *PostgresSettlementStore) SaveHostAccount(ctx context.Context, hostID uuid.UUID, accountID string) (string, error) {
	var saved string
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, hostID); err != nil {
			return fmt.Errorf("ensure account: %w", err)
		}
		if _, err := tx.Exec(ctx,
			`INSERT INTO app.host_payout_accounts (account_id, stripe_account_id) VALUES ($1, $2)
			 ON CONFLICT (account_id) DO NOTHING`, hostID, accountID); err != nil {
			return fmt.Errorf("insert host payout account: %w", err)
		}
		return tx.QueryRow(ctx,
			`SELECT stripe_account_id FROM app.host_payout_accounts WHERE account_id = $1`, hostID,
		).Scan(&saved)
	})
	if err != nil {
		return "", fmt.Errorf("save host payout account: %w", err)
	}
	return saved, nil
}

func (store *PostgresSettlementStore) IsAdmin(ctx context.Context, accountID uuid.UUID) (bool, error) {
	var admin bool
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT app.is_admin()`).Scan(&admin)
	})
	if err != nil {
		return false, fmt.Errorf("check admin: %w", err)
	}
	return admin, nil
}

func (store *PostgresSettlementStore) ListBlocked(ctx context.Context, adminID uuid.UUID, limit int) ([]BlockedSettlement, error) {
	blocked := []BlockedSettlement{}
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT booking_id, listing_title, host_name, ends_on, payout_cents, cashback_cents, currency, reason,
			        blocked_at, can_retry
			 FROM app.blocked_settlements($1)`, limit)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item BlockedSettlement
			var endsOn time.Time
			if err := rows.Scan(&item.BookingID, &item.ListingTitle, &item.HostName, &endsOn, &item.PayoutCents,
				&item.CashbackCents, &item.Currency, &item.Reason, &item.BlockedAt, &item.CanRetry); err != nil {
				return err
			}
			item.EndsOn = endsOn.Format(time.DateOnly)
			blocked = append(blocked, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list blocked settlements: %w", err)
	}
	return blocked, nil
}

func (store *PostgresSettlementStore) Retry(ctx context.Context, adminID, bookingID uuid.UUID) (bool, error) {
	var released bool
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT app.retry_blocked_settlement($1)`, bookingID).Scan(&released)
	})
	if err != nil {
		return false, fmt.Errorf("retry blocked settlement: %w", err)
	}
	return released, nil
}

func (store *PostgresSettlementStore) ListDisputes(ctx context.Context, adminID uuid.UUID, onlyDispute string, limit int) ([]PaymentDispute, error) {
	disputes := []PaymentDispute{}
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT dispute_id, listing_title, host_name, status, reason, amount_cents, currency, transfer_id,
			        paid_out_cents, reversible_cents, reversed_cents, can_reverse
			 FROM app.team_payment_disputes($1, $2)`, onlyDispute, limit)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item PaymentDispute
			if err := rows.Scan(&item.ID, &item.ListingTitle, &item.HostName, &item.Status, &item.Reason,
				&item.AmountCents, &item.Currency, &item.TransferID, &item.PaidOutCents, &item.ReversibleCents,
				&item.ReversedCents, &item.CanReverse); err != nil {
				return err
			}
			disputes = append(disputes, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list payment disputes: %w", err)
	}
	return disputes, nil
}

func (store *PostgresSettlementStore) RecordReversal(ctx context.Context, adminID uuid.UUID, disputeID, reversalID string, cents int) (bool, error) {
	var recorded bool
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT app.record_dispute_reversal($1, $2, $3)`, disputeID, reversalID, cents).Scan(&recorded)
	})
	if err != nil {
		return false, fmt.Errorf("record reversal: %w", err)
	}
	return recorded, nil
}

func (store *PostgresSettlementStore) ListFailedRefunds(ctx context.Context, adminID uuid.UUID, limit int) ([]FailedRefund, error) {
	refunds := []FailedRefund{}
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		rows, err := tx.Query(ctx,
			`SELECT refund_id, listing_title, guest_name, amount_cents, currency, failed_at, can_resolve
			 FROM app.team_failed_refunds($1)`, limit)
		if err != nil {
			return err
		}
		defer rows.Close()
		for rows.Next() {
			var item FailedRefund
			if err := rows.Scan(&item.ID, &item.ListingTitle, &item.GuestName, &item.AmountCents, &item.Currency,
				&item.FailedAt, &item.CanResolve); err != nil {
				return err
			}
			refunds = append(refunds, item)
		}
		return rows.Err()
	})
	if err != nil {
		return nil, fmt.Errorf("list failed refunds: %w", err)
	}
	return refunds, nil
}

func (store *PostgresSettlementStore) ResolveFailedRefund(ctx context.Context, adminID uuid.UUID, refundID, note string) (bool, error) {
	var resolved bool
	err := db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT app.resolve_failed_refund($1, $2)`, refundID, note).Scan(&resolved)
	})
	if err != nil {
		return false, fmt.Errorf("resolve failed refund: %w", err)
	}
	return resolved, nil
}

func textOrEmpty(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}
