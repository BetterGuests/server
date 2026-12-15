import json
import sys
from pathlib import Path

import cv2
import numpy as np

HERE = Path(__file__).parent
SIDE = 640


def ellipse_mask(center, axes, softness=1.5):
    ys, xs = np.mgrid[0:SIDE, 0:SIDE].astype(np.float32)
    radius = np.sqrt(((xs - center[0]) / axes[0]) ** 2 + ((ys - center[1]) / axes[1]) ** 2)
    return np.clip((1 - radius) * min(axes) / softness + 0.5, 0, 1)[..., None]


def paint(canvas, mask, color):
    canvas += mask * (np.array(color, np.float32) - canvas)


def drawn_face(skin, hair, eye_gap, mouth_width, face_width):
    canvas = np.full((SIDE, SIDE, 3), (170, 160, 150), np.float32)
    paint(canvas, ellipse_mask((320, 285), (face_width + 28, 215)), hair)
    head = ellipse_mask((320, 330), (face_width, 195))
    ys, xs = np.mgrid[0:SIDE, 0:SIDE].astype(np.float32)
    depth = np.sqrt(np.clip(1 - ((xs - 320) / (face_width * 1.15)) ** 2 - ((ys - 320) / 230) ** 2, 0, 1))
    shaded = np.array(skin, np.float32) * (0.62 + 0.45 * depth)[..., None]
    canvas += head * (shaded - canvas)
    for direction in (-1, 1):
        x = 320 + direction * eye_gap
        paint(canvas, 0.55 * ellipse_mask((x, 285), (48, 30), 14), np.array(skin) * 0.55)
        paint(canvas, ellipse_mask((x, 252), (44, 8), 4), np.array(hair) * 0.9)
        paint(canvas, ellipse_mask((x, 288), (30, 14)), (225, 228, 232))
        paint(canvas, ellipse_mask((x, 288), (13, 13)), (50, 60, 80))
        paint(canvas, ellipse_mask((x, 288), (6, 6)), (12, 12, 14))
        paint(canvas, ellipse_mask((x - 4, 283), (3, 3)), (250, 250, 250))
        paint(canvas, ellipse_mask((x, 276), (33, 4)), np.array(hair) * 0.7)
        paint(canvas, 0.8 * ellipse_mask((320 + direction * 18, 366), (11, 7), 3), np.array(skin) * 0.45)
    paint(canvas, 0.5 * ellipse_mask((320, 325), (11, 52), 8), np.minimum(np.array(skin) * 1.25, 255))
    paint(canvas, 0.45 * ellipse_mask((320, 375), (30, 16), 10), np.array(skin) * 0.65)
    paint(canvas, ellipse_mask((320, 418), (mouth_width, 17), 3), (90, 85, 165))
    paint(canvas, ellipse_mask((320, 418), (mouth_width - 6, 3), 2), (45, 35, 90))
    return cv2.GaussianBlur(np.clip(canvas, 0, 255).astype(np.uint8), (0, 0), 1.2)


def scene():
    first = drawn_face((135, 170, 215), (30, 40, 55), 68, 52, 142)
    second = drawn_face((90, 125, 180), (18, 20, 24), 62, 62, 152)
    return {"drawn_a": first, "drawn_b": second}


def main(models):
    detector = cv2.FaceDetectorYN.create(str(models / "face_detection_yunet_2023mar.onnx"), "", (SIDE, SIDE), 0.8)
    recognizer = cv2.FaceRecognizerSF.create(str(models / "face_recognition_sface_2021dec.onnx"), "")
    golden = {"opencv": cv2.__version__, "pictures": {}}
    templates = {}
    for name, picture in scene().items():
        cv2.imwrite(str(HERE / f"{name}.png"), picture)
        detector.setInputSize((SIDE, SIDE))
        _, faces = detector.detect(picture)
        if faces is None:
            sys.exit(f"no face detected in {name}")
        largest = max(faces, key=lambda face: face[2] * face[3])
        aligned = recognizer.alignCrop(picture, largest)
        cv2.imwrite(str(HERE / f"{name}_aligned.png"), aligned)
        templates[name] = recognizer.feature(aligned).copy()
        golden["pictures"][name] = {
            "box": [float(value) for value in largest[:4]],
            "landmarks": [float(value) for value in largest[4:14]],
            "score": float(largest[14]),
            "template": [float(value) for value in templates[name][0]],
        }
    golden["similarity"] = float(
        recognizer.match(templates["drawn_a"], templates["drawn_b"], cv2.FaceRecognizerSF_FR_COSINE)
    )
    (HERE / "reference.json").write_text(json.dumps(golden, indent=1) + "\n")
    for name, entry in golden["pictures"].items():
        print(name, round(entry["score"], 4), [round(v, 1) for v in entry["box"]])
    print("similarity", golden["similarity"])


if __name__ == "__main__":
    main(Path(sys.argv[1]))
