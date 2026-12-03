package identity

import (
	"context"
	"errors"
	"slices"

	"github.com/google/uuid"
)

var NeverFaceStates = []string{"MD", "OR"}

var DefaultBlockedFaceStates = []string{"CO", "IL", "TX", "WA"}

var (
	ErrFaceLocationRequired = errors.New("for the selfie check, choose the state you're in right now; or continue with your ID only")
	ErrFaceAdultsOnly       = errors.New("the selfie check is only for adults who have confirmed their age; continue with your ID only")
)

type adultChecker interface {
	AdultConfirmed(ctx context.Context, accountID uuid.UUID) (bool, error)
}

func (service *Service) faceOffered(state, current string) bool {
	return service.faces != nil && state != "" && current != "" &&
		slices.Contains(service.faceStates, state) && slices.Contains(service.faceStates, current)
}

func (service *Service) StartAt(ctx context.Context, accountID uuid.UUID, consented bool, policyVersion, state, current string) (Started, error) {
	if !consented {
		return Started{}, ErrConsentRequired
	}
	if policyVersion == BiometricPolicyVersion && service.faces != nil {
		if current == "" {
			return Started{}, ErrFaceLocationRequired
		}
		if !service.faceOffered(state, current) {
			return Started{}, ErrPolicyOutdated
		}
		ages, ok := service.store.(adultChecker)
		if !ok {
			return Started{}, ErrFaceAdultsOnly
		}
		adult, err := ages.AdultConfirmed(ctx, accountID)
		if err != nil {
			return Started{}, err
		}
		if !adult {
			return Started{}, ErrFaceAdultsOnly
		}
	}
	return service.Start(ctx, accountID, consented, policyVersion, state)
}

type selfieDeleter interface {
	MarkDeleted(ctx context.Context, documentID uuid.UUID) error
}

func (service *Service) deleteUnmeasuredSelfie(ctx context.Context, documents []Document) {
	if service.objects == nil {
		return
	}
	deleter, _ := service.store.(selfieDeleter)
	for _, document := range documents {
		if document.Side != SideSelfie || document.Deleted {
			continue
		}
		if err := service.objects.Remove(context.WithoutCancel(ctx), document.ObjectKey); err != nil {
			continue
		}
		if deleter != nil {
			_ = deleter.MarkDeleted(context.WithoutCancel(ctx), document.ID)
		}
	}
}
