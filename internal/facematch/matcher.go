package facematch

import (
	"context"
	"errors"
	"fmt"

	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
)

const quarterTurns = 4

var errNoFace = errors.New("no face found")

func (matcher *Matcher) Compare(ctx context.Context, documentPhoto, selfie []byte) (comparison identity.FaceComparison, err error) {
	select {
	case matcher.busy <- struct{}{}:
	case <-ctx.Done():
		return identity.FaceComparison{}, ctx.Err()
	}
	defer func() { <-matcher.busy }()
	defer func() {
		if recovered := recover(); recovered != nil {
			comparison, err = identity.FaceComparison{}, fmt.Errorf("face comparison stopped: %T", recovered)
		}
	}()

	documentTemplate, _, err := matcher.templateOf(ctx, documentPhoto)
	defer clear(documentTemplate)
	if errors.Is(err, errNoFace) {
		return identity.FaceComparison{Status: identity.FaceNotFoundOnDocument}, nil
	}
	if err != nil {
		return identity.FaceComparison{}, fmt.Errorf("document photo: %w", err)
	}
	selfieTemplate, selfieFaces, err := matcher.templateOf(ctx, selfie)
	defer clear(selfieTemplate)
	if errors.Is(err, errNoFace) {
		return identity.FaceComparison{Status: identity.FaceNotFoundInSelfie}, nil
	}
	if err != nil {
		return identity.FaceComparison{}, fmt.Errorf("selfie: %w", err)
	}
	score, err := cosineSimilarity(documentTemplate, selfieTemplate)
	if err != nil {
		return identity.FaceComparison{}, err
	}
	return identity.FaceComparison{Status: identity.FaceCompared, Score: score, SeveralFacesInSelfie: selfieFaces > 1}, nil
}

func (matcher *Matcher) templateOf(ctx context.Context, encoded []byte) ([]float32, int, error) {
	decoded, err := decodePicture(encoded)
	if err != nil {
		return nil, 0, err
	}
	shrunk := decoded.shrunkTo(longestSide)
	defer func() {
		clear(decoded.pixels)
		clear(shrunk.pixels)
	}()
	turned, faces, err := matcher.facesInBestOrientation(ctx, shrunk)
	if err != nil {
		return nil, 0, err
	}
	defer clear(turned.pixels)
	if len(faces) == 0 {
		return nil, 0, errNoFace
	}
	aligned, err := alignedFace(turned, largestFace(faces).landmarks)
	if err != nil {
		return nil, 0, err
	}
	defer clear(aligned.pixels)
	template, err := faceTemplate(ctx, matcher.recognizer, aligned)
	return template, len(faces), err
}

func (matcher *Matcher) facesInBestOrientation(ctx context.Context, source picture) (picture, []detection, error) {
	faces, err := detectFaces(ctx, matcher.detector, source)
	if err != nil || len(faces) > 0 {
		return source, faces, err
	}
	best := source
	turned := source
	for range quarterTurns - 1 {
		turned = turned.turnedClockwise()
		candidates, err := detectFaces(ctx, matcher.detector, turned)
		if err != nil {
			return picture{}, nil, err
		}
		if len(candidates) > 0 && (len(faces) == 0 || largestFace(candidates).score > largestFace(faces).score) {
			best, faces = turned, candidates
		}
	}
	return best, faces, nil
}
