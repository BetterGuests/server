package hostbilling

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

type PostgresStore struct{ DB *pgxpool.Pool }

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore { return &PostgresStore{DB: pool} }

func (store *PostgresStore) Account(ctx context.Context, hostID uuid.UUID) (Account, bool, error) {
	account := Account{HostID: hostID}
	var method, brand, last4 *string
	var month, year *int
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT stripe_customer_id, payment_method_id, card_brand, card_last4, card_exp_month, card_exp_year
			FROM app.host_billing_accounts WHERE host_id = $1`, hostID,
		).Scan(&account.StripeCustomerID, &method, &brand, &last4, &month, &year)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Account{}, false, nil
	}
	if err != nil {
		return Account{}, false, fmt.Errorf("select host billing account: %w", err)
	}
	account.PaymentMethodID = deref(method)
	account.Card = Card{Brand: deref(brand), Last4: deref(last4), ExpMonth: derefInt(month), ExpYear: derefInt(year)}
	return account, true, nil
}

func (store *PostgresStore) SaveCustomer(ctx context.Context, hostID uuid.UUID, customerID string) (Account, error) {
	account := Account{HostID: hostID}
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		if _, err := tx.Exec(ctx, `INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING`, hostID); err != nil {
			return fmt.Errorf("ensure host account: %w", err)
		}
		return tx.QueryRow(ctx, `
			INSERT INTO app.host_billing_accounts (host_id, stripe_customer_id) VALUES ($1, $2)
			ON CONFLICT (host_id) DO UPDATE SET host_id = EXCLUDED.host_id
			RETURNING stripe_customer_id`, hostID, customerID,
		).Scan(&account.StripeCustomerID)
	})
	if err != nil {
		return Account{}, fmt.Errorf("save host billing customer: %w", err)
	}
	return account, nil
}

func (store *PostgresStore) SaveCard(ctx context.Context, hostID uuid.UUID, setup CardSetup) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			UPDATE app.host_billing_accounts
			SET payment_method_id = $2, card_brand = $3, card_last4 = $4, card_exp_month = $5, card_exp_year = $6,
			    updated_at = now()
			WHERE host_id = $1`,
			hostID, setup.PaymentMethodID, setup.Card.Brand, setup.Card.Last4, setup.Card.ExpMonth, setup.Card.ExpYear)
		if err != nil {
			return fmt.Errorf("save host card: %w", err)
		}
		return nil
	})
}

func (store *PostgresStore) Charge(ctx context.Context, hostID, bookingID uuid.UUID) (Charge, bool, error) {
	charge := Charge{HostID: hostID, BookingID: bookingID}
	var intent, reason *string
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT base_cents, amount_cents, currency, status, payment_intent_id, failure_reason, attempts, updated_at
			FROM app.host_fee_charges WHERE booking_id = $1`, bookingID,
		).Scan(&charge.BaseCents, &charge.AmountCents, &charge.Currency, &charge.Status, &intent, &reason, &charge.Attempts, &charge.UpdatedAt)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Charge{}, false, nil
	}
	if err != nil {
		return Charge{}, false, fmt.Errorf("select host fee charge: %w", err)
	}
	charge.PaymentIntentID = deref(intent)
	charge.FailureReason = deref(reason)
	return charge, true, nil
}

func (store *PostgresStore) SaveCharge(ctx context.Context, charge Charge) error {
	return db.WithUserTx(ctx, store.DB, charge.HostID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			INSERT INTO app.host_fee_charges
			    (booking_id, host_id, base_cents, amount_cents, currency, status, payment_intent_id, failure_reason, attempts)
			VALUES ($1, $2, $3, $4, $5, $6, NULLIF($7, ''), NULLIF($8, ''), $9)
			ON CONFLICT (booking_id) DO UPDATE
			SET status = EXCLUDED.status, payment_intent_id = EXCLUDED.payment_intent_id,
			    failure_reason = EXCLUDED.failure_reason, attempts = EXCLUDED.attempts, updated_at = now()`,
			charge.BookingID, charge.HostID, charge.BaseCents, charge.AmountCents, charge.Currency,
			charge.Status, charge.PaymentIntentID, charge.FailureReason, charge.Attempts)
		if err != nil {
			return fmt.Errorf("save host fee charge: %w", err)
		}
		return nil
	})
}

func (store *PostgresStore) OnHold(ctx context.Context, hostID uuid.UUID) (bool, error) {
	var held bool
	if err := store.DB.QueryRow(ctx, `SELECT app.host_billing_on_hold($1)`, hostID).Scan(&held); err != nil {
		return false, fmt.Errorf("check host billing hold: %w", err)
	}
	return held, nil
}

func (store *PostgresStore) FailedCharges(ctx context.Context, limit int, minAge time.Duration, onlyHost uuid.UUID) ([]FailedCharge, error) {
	var host *uuid.UUID
	if onlyHost != uuid.Nil {
		host = &onlyHost
	}
	rows, err := store.DB.Query(ctx,
		`SELECT booking_id, host_id FROM app.failed_host_fee_charges($1, $2, $3)`,
		limit, int(minAge.Seconds()), host)
	if err != nil {
		return nil, fmt.Errorf("query failed host fees: %w", err)
	}
	defer rows.Close()
	var failed []FailedCharge
	for rows.Next() {
		var item FailedCharge
		if err := rows.Scan(&item.BookingID, &item.HostID); err != nil {
			return nil, fmt.Errorf("scan failed host fee: %w", err)
		}
		failed = append(failed, item)
	}
	return failed, rows.Err()
}

func deref(value *string) string {
	if value == nil {
		return ""
	}
	return *value
}

func derefInt(value *int) int {
	if value == nil {
		return 0
	}
	return *value
}
