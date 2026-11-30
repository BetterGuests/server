package profiles

import (
	"context"
	"errors"
	"fmt"
	"net/http"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/db"
	"github.com/google/uuid"
	"github.com/jackc/pgx/v5"
)

const (
	maxPublicReviews = 100
	missingName      = "Guest"
	missingHostName  = "Host"
	hostAuthorRole   = "host"
)

var ErrProfileNotFound = errors.New("profile not found")

type PublicReview struct {
	ID         uuid.UUID `json:"id"`
	AuthorRole string    `json:"author_role"`
	AuthorName string    `json:"author_name"`
	Rating     int       `json:"rating"`
	Comment    string    `json:"comment"`
	CreatedAt  time.Time `json:"created_at"`
}

type PublicReviews struct {
	Count   int            `json:"count"`
	Average float64        `json:"average"`
	Reviews []PublicReview `json:"reviews"`
}

type PublicProfile struct {
	ID           uuid.UUID     `json:"id"`
	Name         string        `json:"name"`
	AvatarURL    string        `json:"avatar_url,omitempty"`
	MemberSince  time.Time     `json:"member_since"`
	Verified     bool          `json:"verified"`
	ListingIDs   []uuid.UUID   `json:"listing_ids"`
	GuestReviews PublicReviews `json:"guest_reviews"`
}

type PublicStore interface {
	PublicProfile(ctx context.Context, userID uuid.UUID, reviewLimit int) (PublicProfile, error)
}

type VerificationChecker interface {
	CurrentVerificationID(ctx context.Context, accountID uuid.UUID) (uuid.UUID, bool, error)
}

type PublicReader interface {
	Public(ctx context.Context, userID uuid.UUID) (PublicProfile, error)
}

type PublicProfileService struct {
	store    PublicStore
	verified VerificationChecker
}

func NewPublicProfileService(store PublicStore, verified VerificationChecker) *PublicProfileService {
	return &PublicProfileService{store: store, verified: verified}
}

func (service *PublicProfileService) Public(ctx context.Context, userID uuid.UUID) (PublicProfile, error) {
	profile, err := service.store.PublicProfile(ctx, userID, maxPublicReviews)
	if err != nil {
		return PublicProfile{}, err
	}
	if profile.Name == "" {
		profile.Name = missingName
	}
	for index := range profile.GuestReviews.Reviews {
		review := &profile.GuestReviews.Reviews[index]
		review.AuthorRole = hostAuthorRole
		if review.AuthorName == "" {
			review.AuthorName = missingHostName
		}
	}
	if service.verified != nil {
		_, current, err := service.verified.CurrentVerificationID(ctx, userID)
		if err != nil {
			return PublicProfile{}, fmt.Errorf("check profile verification: %w", err)
		}
		profile.Verified = current
	}
	return profile, nil
}

func (store *PostgresProfileStore) PublicProfile(ctx context.Context, userID uuid.UUID, reviewLimit int) (PublicProfile, error) {
	profile := PublicProfile{
		ID:           userID,
		ListingIDs:   []uuid.UUID{},
		GuestReviews: PublicReviews{Reviews: []PublicReview{}},
	}
	err := db.WithPublicTx(ctx, store.DB, func(tx pgx.Tx) error {
		if err := tx.QueryRow(ctx,
			`SELECT display_name, avatar_url, member_since FROM app.public_profile($1)`, userID,
		).Scan(&profile.Name, &profile.AvatarURL, &profile.MemberSince); err != nil {
			return err
		}
		listed, err := tx.Query(ctx,
			`SELECT l.id FROM app.listings l
			 WHERE l.host_id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)
			 ORDER BY l.created_at DESC, l.id`, userID)
		if err != nil {
			return fmt.Errorf("list profile listings: %w", err)
		}
		if profile.ListingIDs, err = pgx.AppendRows(profile.ListingIDs, listed, pgx.RowTo[uuid.UUID]); err != nil {
			return fmt.Errorf("read profile listings: %w", err)
		}
		rows, err := tx.Query(ctx,
			`SELECT id, author_name, rating, comment, created_at, total, average
			 FROM app.public_guest_reviews($1, $2)`, userID, reviewLimit)
		if err != nil {
			return fmt.Errorf("list profile reviews: %w", err)
		}
		defer rows.Close()
		for rows.Next() {
			var review PublicReview
			if err := rows.Scan(&review.ID, &review.AuthorName, &review.Rating, &review.Comment, &review.CreatedAt,
				&profile.GuestReviews.Count, &profile.GuestReviews.Average); err != nil {
				return fmt.Errorf("read profile review: %w", err)
			}
			profile.GuestReviews.Reviews = append(profile.GuestReviews.Reviews, review)
		}
		return rows.Err()
	})
	if errors.Is(err, pgx.ErrNoRows) {
		return PublicProfile{}, ErrProfileNotFound
	}
	if err != nil {
		return PublicProfile{}, fmt.Errorf("load public profile: %w", err)
	}
	return profile, nil
}

func (handler *HTTPHandler) WithPublicProfiles(public PublicReader) *HTTPHandler {
	handler.public = public
	return handler
}

func (handler *HTTPHandler) GetPublicProfile(w http.ResponseWriter, r *http.Request) {
	userID, err := uuid.Parse(r.PathValue("user_id"))
	if err != nil {
		writeError(w, http.StatusNotFound, ErrProfileNotFound.Error())
		return
	}
	handler.writePublicProfile(w, r, userID)
}

func (handler *HTTPHandler) GetOwnProfile(w http.ResponseWriter, r *http.Request) {
	userID, ok := actor(w, r)
	if !ok {
		return
	}
	handler.writePublicProfile(w, r, userID)
}

func (handler *HTTPHandler) writePublicProfile(w http.ResponseWriter, r *http.Request, userID uuid.UUID) {
	if handler.public == nil {
		writeError(w, http.StatusNotFound, ErrProfileNotFound.Error())
		return
	}
	profile, err := handler.public.Public(r.Context(), userID)
	if errors.Is(err, ErrProfileNotFound) {
		writeError(w, http.StatusNotFound, ErrProfileNotFound.Error())
		return
	}
	if err != nil {
		writeServiceError(w, err)
		return
	}
	writeJSON(w, http.StatusOK, profile)
}
