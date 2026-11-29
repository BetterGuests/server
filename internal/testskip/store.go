package testskip

import (
	"context"
	"errors"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
	"github.com/jackc/pgx/v5/pgxpool"
)

const exclusionViolation = "23P01"

type PostgresTimeSkipStore struct {
	DB *pgxpool.Pool
}

func NewPostgresTimeSkipStore(pool *pgxpool.Pool) *PostgresTimeSkipStore {
	return &PostgresTimeSkipStore{DB: pool}
}

func (store *PostgresTimeSkipStore) Booking(ctx context.Context, memberID, bookingID uuid.UUID) (Booking, error) {
	var booking Booking
	err := db.WithUserTx(ctx, store.DB, memberID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT status, nights, time_zone FROM app.test_booking($1)`, bookingID,
		).Scan(&booking.Status, &booking.Nights, &booking.TimeZone)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return Booking{}, ErrNotTestBooking
	}
	if err != nil {
		return Booking{}, fmt.Errorf("select test booking: %w", err)
	}
	return booking, nil
}

func (store *PostgresTimeSkipStore) Move(ctx context.Context, memberID, bookingID uuid.UUID, move Move) error {
	var moved bool
	err := db.WithUserTx(ctx, store.DB, memberID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx,
			`SELECT app.move_test_booking($1, $2, $3, $4::time)`,
			bookingID, move.StartsOn, move.EndsOn, move.CheckOutTime,
		).Scan(&moved)
	})
	var pgError *pgconn.PgError
	if errors.As(err, &pgError) && pgError.Code == exclusionViolation {
		return ErrDatesTaken
	}
	if err != nil {
		return fmt.Errorf("update test booking dates: %w", err)
	}
	if !moved {
		return ErrNotTestBooking
	}
	return nil
}
