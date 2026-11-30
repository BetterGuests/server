//go:build !facemodels

package facematch

import (
	"errors"
	"io/fs"
)

var ErrModelsNotBundled = errors.New("this build has no face models: build with -tags facemodels or set IDENTITY_FACE_MODEL_DIR")

func embeddedModels() (fs.FS, error) {
	return nil, ErrModelsNotBundled
}
