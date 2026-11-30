package facematch

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io/fs"
	"math"
	"os"
	"path/filepath"
	"testing"
	"time"

	"github.com/BetterGuests/BetterGuests-Server/internal/identity"
)

type referencePicture struct {
	Box       []float64 `json:"box"`
	Landmarks []float64 `json:"landmarks"`
	Score     float64   `json:"score"`
	Template  []float32 `json:"template"`
}

type reference struct {
	Pictures   map[string]referencePicture `json:"pictures"`
	Similarity float64                     `json:"similarity"`
}

func loadedMatcher(t *testing.T) *Matcher {
	t.Helper()
	directory := os.Getenv("IDENTITY_FACE_MODEL_DIR")
	if directory == "" {
		directory = "models"
	}
	matcher, err := Load(context.Background(), directory)
	if errors.Is(err, fs.ErrNotExist) && os.Getenv("FACEMATCH_REQUIRE_MODELS") != "1" {
		t.Skip("face models are not present; run go run ./cmd/facemodels")
	}
	if err != nil {
		t.Fatal(err)
	}
	return matcher
}

func testFile(t *testing.T, name string) []byte {
	t.Helper()
	content, err := os.ReadFile(filepath.Join("testdata", name))
	if err != nil {
		t.Fatal(err)
	}
	return content
}

func openCVReference(t *testing.T) reference {
	t.Helper()
	var expected reference
	if err := json.Unmarshal(testFile(t, "reference.json"), &expected); err != nil {
		t.Fatal(err)
	}
	return expected
}

func drawnPicture(t *testing.T, name string) picture {
	t.Helper()
	decoded, err := decodePicture(testFile(t, name))
	if err != nil {
		t.Fatal(err)
	}
	return decoded
}

func asJPEG(t *testing.T, source picture) []byte {
	t.Helper()
	canvas := image.NewRGBA(image.Rect(0, 0, source.width, source.height))
	for y := range source.height {
		for x := range source.width {
			pixel := source.pixels[(y*source.width+x)*channelCount:]
			canvas.Set(x, y, color.RGBA{pixel[0], pixel[1], pixel[2], 255})
		}
	}
	var out bytes.Buffer
	if err := jpeg.Encode(&out, canvas, &jpeg.Options{Quality: 95}); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

func blankPhoto(t *testing.T) []byte {
	t.Helper()
	var out bytes.Buffer
	if err := png.Encode(&out, image.NewGray(image.Rect(0, 0, 700, 600))); err != nil {
		t.Fatal(err)
	}
	return out.Bytes()
}

func sideBySide(first, second picture) picture {
	joined := newPicture(first.width+second.width, max(first.height, second.height))
	for y := range joined.height {
		copy(joined.pixels[y*joined.width*channelCount:], first.pixels[y*first.width*channelCount:(y+1)*first.width*channelCount])
		copy(joined.pixels[(y*joined.width+first.width)*channelCount:], second.pixels[y*second.width*channelCount:(y+1)*second.width*channelCount])
	}
	return joined
}

func TestDetectorMatchesOpenCVOnDrawnFaces(t *testing.T) {
	matcher := loadedMatcher(t)
	for name, expected := range openCVReference(t).Pictures {
		faces, err := detectFaces(context.Background(), matcher.detector, drawnPicture(t, name+".png"))
		if err != nil || len(faces) != 1 {
			t.Fatalf("%s: %d faces, %v", name, len(faces), err)
		}
		face := faces[0]
		if math.Abs(face.score-expected.Score) > 0.002 {
			t.Errorf("%s score %f, OpenCV %f", name, face.score, expected.Score)
		}
		got := []float64{face.left, face.top, face.width, face.height}
		for i, value := range got {
			if math.Abs(value-expected.Box[i]) > 0.5 {
				t.Errorf("%s box %v, OpenCV %v", name, got, expected.Box)
				break
			}
		}
		for i, mark := range face.landmarks {
			if math.Abs(mark.x-expected.Landmarks[i*2]) > 0.5 || math.Abs(mark.y-expected.Landmarks[i*2+1]) > 0.5 {
				t.Errorf("%s landmark %d at %v", name, i, mark)
			}
		}
	}
}

func TestRecognizerMatchesOpenCVOnTheSameAlignedPicture(t *testing.T) {
	matcher := loadedMatcher(t)
	for name, expected := range openCVReference(t).Pictures {
		template, err := faceTemplate(context.Background(), matcher.recognizer, drawnPicture(t, name+"_aligned.png"))
		if err != nil {
			t.Fatal(err)
		}
		for i := range template {
			if math.Abs(float64(template[i]-expected.Template[i])) > 0.001 {
				t.Fatalf("%s value %d: %f, OpenCV %f", name, i, template[i], expected.Template[i])
			}
		}
	}
}

func TestWholeComparisonStaysCloseToOpenCV(t *testing.T) {
	matcher := loadedMatcher(t)
	first, second := testFile(t, "drawn_a.png"), testFile(t, "drawn_b.png")
	started := time.Now()
	comparison, err := matcher.Compare(context.Background(), first, second)
	if err != nil {
		t.Fatal(err)
	}
	t.Logf("two 640px pictures compared in %s", time.Since(started))
	expected := openCVReference(t).Similarity
	if comparison.Status != identity.FaceCompared || math.Abs(comparison.Score-expected) > 0.01 || comparison.SeveralFacesInSelfie {
		t.Errorf("got %+v, OpenCV similarity %f", comparison, expected)
	}
	same, err := matcher.Compare(context.Background(), first, first)
	if err != nil || same.Score < 0.999 {
		t.Errorf("a picture against itself: %+v, %v", same, err)
	}
}

func TestReportsWhichPhotoHasNoFace(t *testing.T) {
	matcher := loadedMatcher(t)
	face, blank := testFile(t, "drawn_a.png"), blankPhoto(t)
	for _, tc := range []struct {
		document, selfie []byte
		want             identity.FaceMatchStatus
	}{
		{blank, face, identity.FaceNotFoundOnDocument},
		{face, blank, identity.FaceNotFoundInSelfie},
	} {
		comparison, err := matcher.Compare(context.Background(), tc.document, tc.selfie)
		if err != nil || comparison.Status != tc.want || comparison.Score != 0 {
			t.Errorf("want %s, got %+v, %v", tc.want, comparison, err)
		}
	}
}

func TestFlagsSeveralFacesInTheSelfie(t *testing.T) {
	matcher := loadedMatcher(t)
	first := drawnPicture(t, "drawn_a.png")
	both := asJPEG(t, sideBySide(first, drawnPicture(t, "drawn_b.png")))
	comparison, err := matcher.Compare(context.Background(), testFile(t, "drawn_a.png"), both)
	if err != nil || comparison.Status != identity.FaceCompared || !comparison.SeveralFacesInSelfie {
		t.Errorf("got %+v, %v", comparison, err)
	}
}

func TestFindsTheUprightFaceInASidewaysPhoto(t *testing.T) {
	matcher := loadedMatcher(t)
	upright := drawnPicture(t, "drawn_a.png")
	onItsRight := upright.turnedClockwise()
	onItsLeft := onItsRight.turnedClockwise().turnedClockwise()
	for name, sideways := range map[string]picture{"clockwise": onItsRight, "counterclockwise": onItsLeft} {
		comparison, err := matcher.Compare(context.Background(), testFile(t, "drawn_a.png"), asJPEG(t, sideways))
		if err != nil || comparison.Status != identity.FaceCompared || comparison.Score < 0.9 {
			t.Errorf("%s: got %+v, %v", name, comparison, err)
		}
	}
}

func TestStopsWhenTimeRunsOut(t *testing.T) {
	matcher := loadedMatcher(t)
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	face := testFile(t, "drawn_a.png")
	if comparison, err := matcher.Compare(ctx, face, face); !errors.Is(err, context.Canceled) || comparison.Status != "" {
		t.Errorf("got %+v, %v", comparison, err)
	}
}

func TestUnreadablePhotosGiveAnErrorAndNoScore(t *testing.T) {
	matcher := loadedMatcher(t)
	comparison, err := matcher.Compare(context.Background(), []byte("not a photo"), testFile(t, "drawn_a.png"))
	if err == nil || comparison.Status != "" || comparison.Score != 0 {
		t.Errorf("got %+v, %v", comparison, err)
	}
}

func TestABrokenModelIsRecoveredAsAnError(t *testing.T) {
	broken := &graph{
		nodes:   []node{{operator: "Relu", inputs: []string{"missing"}, outputs: []string{"out"}}},
		outputs: []string{"out"},
	}
	matcher := &Matcher{detector: broken, recognizer: broken, busy: make(chan struct{}, 1)}
	source := newPicture(64, 64)
	if _, err := matcher.Compare(context.Background(), asJPEG(t, source), asJPEG(t, source)); err == nil {
		t.Error("a model that can't run must not produce a result")
	}
	matcher.detector = nil
	if _, err := matcher.Compare(context.Background(), asJPEG(t, source), asJPEG(t, source)); err == nil {
		t.Error("a crash inside the comparison must come back as an error")
	}
	if len(matcher.busy) != 0 {
		t.Error("the comparison slot was not released")
	}
}

func TestRefusesAModelThatDoesNotMatchItsChecksum(t *testing.T) {
	directory := t.TempDir()
	if err := os.WriteFile(filepath.Join(directory, Detector.File), []byte("tampered"), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := Load(context.Background(), directory); !errors.Is(err, ErrChecksum) {
		t.Errorf("err = %v", err)
	}
}

func TestRefusesToStartWithoutModels(t *testing.T) {
	if _, err := Load(context.Background(), t.TempDir()); !errors.Is(err, fs.ErrNotExist) {
		t.Errorf("err = %v", err)
	}
}

func TestRefusesMalformedModelBytes(t *testing.T) {
	for _, content := range [][]byte{nil, []byte("junk"), {0x3a, 0xff, 0xff}} {
		if _, err := parseModel(content); err == nil {
			t.Errorf("%q parsed", content)
		}
	}
}

func TestAlignmentOfAlreadyAlignedLandmarksKeepsThePicture(t *testing.T) {
	source := drawnPicture(t, "drawn_a_aligned.png")
	aligned, err := alignedFace(source, alignedLandmarks)
	if err != nil || !bytes.Equal(aligned.pixels, source.pixels) {
		t.Errorf("identity alignment changed the picture: %v", err)
	}
	if _, err := alignedFace(source, [landmarkCount]point{}); err == nil {
		t.Error("collapsed landmarks must be refused")
	}
}

func TestFourClockwiseTurnsReturnTheSamePicture(t *testing.T) {
	source := drawnPicture(t, "drawn_a_aligned.png").shrunkTo(60)
	turned := source
	for range quarterTurns {
		turned = turned.turnedClockwise()
	}
	if !bytes.Equal(turned.pixels, source.pixels) {
		t.Error("rotation lost pixels")
	}
}

func TestShrinkingKeepsTheLongestSideWithinTheLimit(t *testing.T) {
	shrunk := newPicture(4000, 3000).shrunkTo(longestSide)
	if shrunk.width != longestSide || shrunk.height != 960 {
		t.Errorf("%dx%d", shrunk.width, shrunk.height)
	}
}

func TestOverlappingDetectionsKeepTheBestOne(t *testing.T) {
	kept := suppressOverlaps([]detection{
		{width: 100, height: 100, score: 0.85},
		{left: 5, width: 100, height: 100, score: 0.95},
		{left: 400, width: 200, height: 200, score: 0.9},
	})
	if len(kept) != 2 || kept[0].score != 0.95 || largestFace(kept).width != 200 {
		t.Errorf("%+v", kept)
	}
}

func BenchmarkFullSizeComparison(b *testing.B) {
	matcher, err := Load(context.Background(), "models")
	if err != nil {
		b.Skip(err)
	}
	content, err := os.ReadFile(filepath.Join("testdata", "drawn_a.png"))
	if err != nil {
		b.Fatal(err)
	}
	decoded, err := png.Decode(bytes.NewReader(content))
	if err != nil {
		b.Fatal(err)
	}
	large := image.NewRGBA(image.Rect(0, 0, 3000, 4000))
	for y := range 4000 {
		for x := range 3000 {
			large.Set(x, y, decoded.At(x*640/3000, y*640/4000))
		}
	}
	var out bytes.Buffer
	if err := jpeg.Encode(&out, large, &jpeg.Options{Quality: 90}); err != nil {
		b.Fatal(err)
	}
	b.ReportAllocs()
	for b.Loop() {
		comparison, err := matcher.Compare(context.Background(), out.Bytes(), out.Bytes())
		if err != nil || comparison.Status != identity.FaceCompared {
			b.Fatal(comparison.Status, err)
		}
	}
}
