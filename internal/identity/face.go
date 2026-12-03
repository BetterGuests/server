package identity

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"math"
	"slices"
	"strings"
)

const faceScorePrecision = 1000

var usStateCodes = strings.Fields("AL AK AZ AR CA CO CT DE DC FL GA HI ID IL IN IA KS KY LA ME MD MA MI MN MS MO MT NE NV NH NJ NM NY NC ND OH OK OR PA RI SC SD TN TX UT VT VA WA WV WI WY")

func OfferedFaceStates(blocked string) ([]string, error) {
	listed, err := blockedFaceStates(blocked)
	if err != nil {
		return nil, err
	}
	var offered []string
	for _, code := range usStateCodes {
		if !slices.Contains(listed, code) && !slices.Contains(NeverFaceStates, code) {
			offered = append(offered, code)
		}
	}
	return offered, nil
}

func blockedFaceStates(raw string) ([]string, error) {
	switch strings.ToLower(strings.TrimSpace(raw)) {
	case "":
		return DefaultBlockedFaceStates, nil
	case "none":
		return nil, nil
	}
	var states []string
	for _, entry := range strings.Split(raw, ",") {
		code := strings.ToUpper(strings.TrimSpace(entry))
		if code == "" {
			continue
		}
		if !slices.Contains(usStateCodes, code) {
			return nil, ErrFaceStates
		}
		states = append(states, code)
	}
	if len(states) == 0 {
		return nil, ErrFaceStates
	}
	return states, nil
}

func usState(license LicenseFacts) string {
	if !license.Read || countryFromBarcode(license.Country) != "USA" {
		return ""
	}
	return license.Jurisdiction
}

func (service *Service) mayMeasure(kind DocumentType, licenseState string) bool {
	return kind == Passport || slices.Contains(service.faceStates, licenseState)
}

func (service *Service) faceOutcome(ctx context.Context, kind DocumentType, licenseState string, documents []Document) FaceMatch {
	if !service.mayMeasure(kind, licenseState) {
		service.deleteUnmeasuredSelfie(ctx, documents)
		return FaceMatch{Status: FaceMatchUnavailable}
	}
	return service.compareFaces(ctx, kind, documents)
}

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
