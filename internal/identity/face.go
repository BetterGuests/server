package identity

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"math"
)

const faceScorePrecision = 1000

func photographedSide(kind DocumentType) Side {
	if kind == Passport {
		return SidePassport
	}
	return SideFront
}

func (service *Service) compareFaces(ctx context.Context, kind DocumentType, documents []Document) FaceMatch {
	comparison, err := service.runComparison(ctx, kind, documents)
	if err != nil {
		slog.Warn("Face comparison unavailable; the reviewer gets no score", "error_kind", errorKind(err))
		return FaceMatch{Status: FaceMatchUnavailable}
	}
	switch comparison.Status {
	case FaceCompared:
		if math.IsNaN(comparison.Score) || comparison.Score < -1 || comparison.Score > 1 {
			return FaceMatch{Status: FaceMatchUnavailable}
		}
		score := math.Round(comparison.Score*faceScorePrecision) / faceScorePrecision
		return FaceMatch{Status: FaceCompared, Score: &score, SeveralFacesInSelfie: comparison.SeveralFacesInSelfie}
	case FaceNotFoundOnDocument, FaceNotFoundInSelfie:
		return FaceMatch{Status: comparison.Status}
	}
	return FaceMatch{Status: FaceMatchUnavailable}
}

func (service *Service) runComparison(ctx context.Context, kind DocumentType, documents []Document) (comparison FaceComparison, err error) {
	defer func() {
		if recovered := recover(); recovered != nil {
			err = fmt.Errorf("face comparison stopped: %T", recovered)
		}
	}()
	if service.objects == nil {
		return FaceComparison{}, ErrStorageNotSetUp
	}
	photos := map[Side][]byte{}
	defer func() {
		for _, photo := range photos {
			clear(photo)
		}
	}()
	for _, side := range []Side{photographedSide(kind), SideSelfie} {
		for _, document := range documents {
			if document.Side != side || document.Deleted {
				continue
			}
			data, err := service.objects.Read(ctx, document.ObjectKey, MaxUploadBytes)
			if err != nil {
				return FaceComparison{}, fmt.Errorf("read photo: %w", err)
			}
			photos[side] = data
		}
		if len(photos[side]) == 0 {
			return FaceComparison{}, errors.New("a photo to compare is missing")
		}
	}
	return service.faces.Compare(ctx, photos[photographedSide(kind)], photos[SideSelfie])
}

func withFaceComparison(outcome Outcome, match FaceMatch) Outcome {
	outcome.Face = &match
	if match.Status == FaceCompared && outcome.Assurance == AssuranceFormatValidated {
		outcome.Assurance = AssuranceSelfieCompared
	}
	return outcome
}
