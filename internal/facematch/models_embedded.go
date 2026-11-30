//go:build facemodels

package facematch

import (
	"embed"
	"io/fs"
)

//go:embed models/face_detection_yunet_2023mar.onnx models/face_recognition_sface_2021dec.onnx
var bundled embed.FS

func embeddedModels() (fs.FS, error) {
	return fs.Sub(bundled, "models")
}
