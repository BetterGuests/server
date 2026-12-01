package trust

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

// PostgresStore runs every call as the account it acts for, under row-level
// security, so one account can never read or write another's records.
type PostgresStore struct{ DB *pgxpool.Pool }

func NewPostgresStore(pool *pgxpool.Pool) *PostgresStore { return &PostgresStore{DB: pool} }

var (
	ErrListingNotFound = errors.New("listing not found")
	ErrNotListingHost  = errors.New("only the listing's host can change this")
	ErrNotAdmin        = errors.New("only the BetterGuests team can do this")
)

// AccountFacts are the guest's own facts, independent of any booking.
type AccountFacts struct {
	PhoneVerified    bool
	AgreementVersion string
	CompletedStays   int
	TeamRequiresID   bool
	SharedIdentifier bool
	LinkedToBan      bool
}

func (store *PostgresStore) Account(ctx context.Context, accountID uuid.UUID) (AccountFacts, error) {
	var facts AccountFacts
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT
				EXISTS (SELECT 1 FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'),
				COALESCE((SELECT version FROM app.guest_agreements WHERE account_id = $1 AND version = $2), ''),
				(SELECT count(*) FROM app.bookings WHERE guest_id = $1 AND completed_at IS NOT NULL),
				EXISTS (SELECT 1 FROM app.account_id_requirements WHERE account_id = $1),
				COALESCE(o.shared, false), COALESCE(o.banned, false)
			FROM (SELECT 1) one
			LEFT JOIN app.identifier_overlap($1) o ON true`,
			accountID, AgreementVersion,
		).Scan(&facts.PhoneVerified, &facts.AgreementVersion, &facts.CompletedStays,
			&facts.TeamRequiresID, &facts.SharedIdentifier, &facts.LinkedToBan)
	})
	if err != nil {
		return AccountFacts{}, fmt.Errorf("read guest facts: %w", err)
	}
	return facts, nil
}

// ListingFacts are what the policy needs about the listing being booked.
type ListingFacts struct {
	RequiresID        bool
	NightlyPriceCents int
	CleaningFeeCents  int
	TimeZone          string
}

func (store *PostgresStore) Listing(ctx context.Context, accountID, listingID uuid.UUID) (ListingFacts, error) {
	var facts ListingFacts
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `
			SELECT require_guest_id, COALESCE(nightly_price_cents, 0), COALESCE(cleaning_fee_cents, 0), COALESCE(time_zone, 'UTC')
			FROM app.listings WHERE id = $1 AND status = 'published'`, listingID,
		).Scan(&facts.RequiresID, &facts.NightlyPriceCents, &facts.CleaningFeeCents, &facts.TimeZone)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return ListingFacts{}, ErrListingNotFound
	}
	if err != nil {
		return ListingFacts{}, fmt.Errorf("read listing facts: %w", err)
	}
	return facts, nil
}

// StayCents is what the nights cost, priced night by night exactly as a
// booking locks its price (app.stay_night_prices, migration 00095).
func (store *PostgresStore) StayCents(ctx context.Context, accountID, listingID uuid.UUID, startsOn, endsOn time.Time) (int, error) {
	var cents int
	err := db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT COALESCE(sum(price_cents), 0)::integer FROM app.stay_night_prices($1, $2::date, $3::date)`,
			listingID, startsOn, endsOn).Scan(&cents)
	})
	if err != nil {
		return 0, fmt.Errorf("price the stay: %w", err)
	}
	return cents, nil
}

// AddIdentifier records a keyed hash of the account's verified phone or of
// a card it used. Recording the same value twice is a no-op.
func (store *PostgresStore) AddIdentifier(ctx context.Context, accountID uuid.UUID, kind string, hash []byte) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		if kind == "phone" {
			// One current phone per account: a changed number replaces the old one.
			if _, err := tx.Exec(ctx, `DELETE FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone' AND value_hash <> $2`, accountID, hash); err != nil {
				return fmt.Errorf("replace phone: %w", err)
			}
		}
		_, err := tx.Exec(ctx, `INSERT INTO app.account_identifiers (account_id, kind, value_hash) VALUES ($1, $2, $3)
			ON CONFLICT DO NOTHING`, accountID, kind, hash)
		if err != nil {
			return fmt.Errorf("record %s: %w", kind, err)
		}
		return nil
	})
}

// RemovePhone forgets the account's phone (it removed its number in Clerk).
func (store *PostgresStore) RemovePhone(ctx context.Context, accountID uuid.UUID) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `DELETE FROM app.account_identifiers WHERE account_id = $1 AND kind = 'phone'`, accountID)
		return err
	})
}

func (store *PostgresStore) AcceptAgreement(ctx context.Context, accountID uuid.UUID, version string) error {
	return db.WithUserTx(ctx, store.DB, accountID.String(), func(tx pgx.Tx) error {
		_, err := tx.Exec(ctx, `INSERT INTO app.guest_agreements (account_id, version) VALUES ($1, $2) ON CONFLICT DO NOTHING`, accountID, version)
		if err != nil {
			return fmt.Errorf("record agreement: %w", err)
		}
		return nil
	})
}

// SetListingRequirement lets a host require the ID check for a listing.
func (store *PostgresStore) SetListingRequirement(ctx context.Context, hostID, listingID uuid.UUID, required bool) error {
	return db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		tag, err := tx.Exec(ctx, `UPDATE app.listings SET require_guest_id = $2 WHERE id = $1 AND host_id = app.current_user_id()`, listingID, required)
		if err != nil {
			return fmt.Errorf("set listing requirement: %w", err)
		}
		if tag.RowsAffected() == 0 {
			return ErrNotListingHost
		}
		return nil
	})
}

func (store *PostgresStore) ListingRequirement(ctx context.Context, hostID, listingID uuid.UUID) (bool, error) {
	var required bool
	err := db.WithUserTx(ctx, store.DB, hostID.String(), func(tx pgx.Tx) error {
		return tx.QueryRow(ctx, `SELECT require_guest_id FROM app.listings WHERE id = $1 AND host_id = app.current_user_id()`, listingID).Scan(&required)
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return false, ErrNotListingHost
	}
	return required, err
}

// SetTeamRequirement lets an admin require (or stop requiring) the ID check
// from an account. Row security refuses anyone who isn't an admin, and an
// admin acting on their own account.
func (store *PostgresStore) SetTeamRequirement(ctx context.Context, adminID, accountID uuid.UUID, required bool, reason string) error {
	return db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		var admin bool
		if err := tx.QueryRow(ctx, `SELECT app.is_admin()`).Scan(&admin); err != nil {
			return err
		}
		if !admin || adminID == accountID {
			return ErrNotAdmin
		}
		if !required {
			_, err := tx.Exec(ctx, `DELETE FROM app.account_id_requirements WHERE account_id = $1`, accountID)
			return err
		}
		// Replace any earlier flag, so the newest reason and admin are kept.
		if _, err := tx.Exec(ctx, `DELETE FROM app.account_id_requirements WHERE account_id = $1`, accountID); err != nil {
			return fmt.Errorf("replace team requirement: %w", err)
		}
		_, err := tx.Exec(ctx, `INSERT INTO app.account_id_requirements (account_id, reason, required_by) VALUES ($1, $2, $3)`,
			accountID, reason, adminID)
		if err != nil {
			return fmt.Errorf("set team requirement: %w", err)
		}
		return nil
	})
}

// SetLinkClearance lets an admin clear (or restore) an account's phone and
// card links after a person reviewed a refusal.
func (store *PostgresStore) SetLinkClearance(ctx context.Context, adminID, accountID uuid.UUID, cleared bool, reason string) error {
	return db.WithUserTx(ctx, store.DB, adminID.String(), func(tx pgx.Tx) error {
		var admin bool
		if err := tx.QueryRow(ctx, `SELECT app.is_admin()`).Scan(&admin); err != nil {
			return err
		}
		if !admin || adminID == accountID {
			return ErrNotAdmin
		}
		if _, err := tx.Exec(ctx, `DELETE FROM app.account_link_clearances WHERE account_id = $1`, accountID); err != nil {
			return fmt.Errorf("replace link clearance: %w", err)
		}
		if !cleared {
			return nil
		}
		_, err := tx.Exec(ctx, `INSERT INTO app.account_link_clearances (account_id, reason, cleared_by) VALUES ($1, $2, $3)`,
			accountID, reason, adminID)
		if err != nil {
			return fmt.Errorf("clear links: %w", err)
		}
		return nil
	})
}

// today returns the current date in a listing's time zone.
func today(now time.Time, zone string) time.Time {
	location, err := time.LoadLocation(zone)
	if err != nil {
		location = time.UTC
	}
	local := now.In(location)
	return time.Date(local.Year(), local.Month(), local.Day(), 0, 0, 0, 0, time.UTC)
}
