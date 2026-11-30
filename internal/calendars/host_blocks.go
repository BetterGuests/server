package calendars

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"

	"github.com/google/uuid"
)

const exclusionViolationCode = "23P01"

func (service *CalendarService) Block(ctx context.Context, hostID, listingID uuid.UUID, startsOn, endsOn string) (Overview, error) {
	dates, err := service.hostRange(startsOn, endsOn)
	if err != nil {
		return Overview{}, err
	}
	if err := service.store.AddHostBlock(ctx, hostID, listingID, dates); err != nil {
		return Overview{}, err
	}
	return service.Overview(ctx, hostID, listingID)
}

func (service *CalendarService) Unblock(ctx context.Context, hostID, listingID, blockID uuid.UUID) (Overview, error) {
	if err := service.store.RemoveHostBlock(ctx, hostID, listingID, blockID); err != nil {
		return Overview{}, err
	}
	return service.Overview(ctx, hostID, listingID)
}

func (service *CalendarService) hostRange(startsOn, endsOn string) (Range, error) {
	starts, startErr := time.Parse(time.DateOnly, startsOn)
	ends, endErr := time.Parse(time.DateOnly, endsOn)
	today := service.today()
	if startErr != nil || endErr != nil || !ends.After(starts) || starts.Before(today) || ends.After(today.AddDate(horizonYears, 0, 0)) {
		return Range{}, ErrInvalidDates
	}
	return Range{StartsOn: starts, EndsOn: ends}, nil
}

func (store *PostgresCalendarStore) AddHostBlock(ctx context.Context, hostID, listingID uuid.UUID, dates Range) error {
	return store.asHost(ctx, hostID, listingID, func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `
			INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on)
			VALUES ($1, $2, $3, $4, $5)`, uuid.New(), listingID, hostID, dates.StartsOn, dates.EndsOn)
		var pgError *pgconn.PgError
		switch {
		case errors.As(err, &pgError) && pgError.Code == exclusionViolationCode:
			return ErrDatesBooked
		case errors.As(err, &pgError) && pgError.Code == uniqueViolationCode:
			return ErrAlreadyBlocked
		case err != nil:
			return fmt.Errorf("block dates: %w", err)
		}
		return nil
	})
}

func (store *PostgresCalendarStore) RemoveHostBlock(ctx context.Context, hostID, listingID, blockID uuid.UUID) error {
	return store.asHost(ctx, hostID, listingID, func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx, `
			DELETE FROM app.listing_calendar_blocks
			WHERE id = $1 AND listing_id = $2 AND feed_id IS NULL`, blockID, listingID)
		if err != nil {
			return fmt.Errorf("unblock dates: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrBlockNotFound
		}
		return nil
	})
}
