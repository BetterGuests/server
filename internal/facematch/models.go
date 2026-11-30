package facematch

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io/fs"
	"os"
)

type Model struct {
	File     string
	Checksum string
	Source   string
}

const modelSource = "https://media.githubusercontent.com/media/opencv/opencv_zoo/main/models/"

var (
	Detector = Model{
		File:     "face_detection_yunet_2023mar.onnx",
		Checksum: "8f2383e4dd3cfbb4553ea8718107fc0423210dc964f9f4280604804ed2552fa4",
		Source:   modelSource + "face_detection_yunet/face_detection_yunet_2023mar.onnx",
	}
	Recognizer = Model{
		File:     "face_recognition_sface_2021dec.onnx",
		Checksum: "0ba9fbfa01b5270c96627c4ef784da859931e02f04419c829e83484087c34e79",
		Source:   modelSource + "face_recognition_sface/face_recognition_sface_2021dec.onnx",
	}
)

var ErrChecksum = errors.New("face model checksum does not match")

func (model Model) Verify(content []byte) error {
	sum := sha256.Sum256(content)
	if hex.EncodeToString(sum[:]) != model.Checksum {
		return fmt.Errorf("%w: %s", ErrChecksum, model.File)
	}
	return nil
}

func (model Model) load(files fs.FS) (*graph, error) {
	content, err := fs.ReadFile(files, model.File)
	if err != nil {
		return nil, fmt.Errorf("read face model %s: %w", model.File, err)
	}
	if err := model.Verify(content); err != nil {
		return nil, err
	}
	parsed, err := parseModel(content)
	if err != nil {
		return nil, fmt.Errorf("parse face model %s: %w", model.File, err)
	}
	return parsed, nil
}

func Load(ctx context.Context, directory string) (*Matcher, error) {
	var files fs.FS
	if directory != "" {
		files = os.DirFS(directory)
	} else {
		embedded, err := embeddedModels()
		if err != nil {
			return nil, err
		}
		files = embedded
	}
	detector, err := Detector.load(files)
	if err != nil {
		return nil, err
	}
	recognizer, err := Recognizer.load(files)
	if err != nil {
		return nil, err
	}
	matcher := &Matcher{detector: detector, recognizer: recognizer, busy: make(chan struct{}, 1)}
	if err := matcher.selfCheck(ctx); err != nil {
		return nil, fmt.Errorf("face models can't run: %w", err)
	}
	return matcher, nil
}

func (matcher *Matcher) selfCheck(ctx context.Context) error {
	if _, err := detectFaces(ctx, matcher.detector, newPicture(detectorDivisor*2, detectorDivisor*2)); err != nil {
		return err
	}
	_, err := faceTemplate(ctx, matcher.recognizer, newPicture(alignedSide, alignedSide))
	return err
}
