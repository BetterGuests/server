"""Generate SYNTHETIC ID document photos for the real-reader test.

Everything here is invented: the names, numbers and dates are fake, there is
no face (the photo area is a plain grey box), and the layouts don't copy any
real issuer's design. Never replace these with real documents.

Needs: pip install zxing-cpp pillow
Run:   python generate.py   (writes license_back.jpg, passport_page.jpg)
"""

from pathlib import Path

import zxingcpp
from PIL import Image, ImageDraw, ImageFilter, ImageFont

HERE = Path(__file__).parent

# AAMVA layout as in internal/verification/barcode_test.go (fake data).
AAMVA = (
    "@\n\x1e\rANSI 636035090002DL00410288ZI03290015DL"
    + "\n".join([
        "DAQD12345678901", "DCSSAMPLE", "DACTEST", "DADPERSON",
        "DBB04091990", "DBA04092031", "DAJIL", "DCGUSA",
    ])
    + "\r"
)


def check_digit(data: str) -> str:
    """ICAO 9303 check digit (weights 7, 3, 1)."""
    total = 0
    for i, char in enumerate(data):
        if char.isdigit():
            value = int(char)
        elif char.isalpha():
            value = ord(char) - 55
        else:  # filler '<'
            value = 0
        total += value * (7, 3, 1)[i % 3]
    return str(total % 10)


def mrz() -> tuple[str, str]:
    """A TD3 passport MRZ with valid check digits, for a fictional holder."""
    number, nationality, birth, sex, expiry = "X1234567<", "UTO", "900409", "F", "310409"
    line1 = f"P<UTOSAMPLE<<TEST<PERSON".ljust(44, "<")
    personal = "".ljust(14, "<")
    body = (
        number + check_digit(number) + nationality + birth + check_digit(birth)
        + sex + expiry + check_digit(expiry) + personal + check_digit(personal)
    )
    composite = number + check_digit(number) + birth + check_digit(birth) + expiry + check_digit(expiry) + personal + check_digit(personal)
    line2 = body + check_digit(composite)
    assert len(line1) == 44 and len(line2) == 44, (len(line1), len(line2))
    return line1, line2


def font(size: int, mono: bool = False):
    for name in (["consola.ttf", "cour.ttf", "DejaVuSansMono.ttf"] if mono else ["arial.ttf", "DejaVuSans.ttf"]):
        try:
            return ImageFont.truetype(name, size)
        except OSError:
            continue
    return ImageFont.load_default()


def photo_like(image: Image.Image, angle: float) -> Image.Image:
    """Slight tilt and blur, like a hand-held phone photo."""
    background = Image.new("RGB", (image.width + 200, image.height + 200), (92, 88, 80))
    background.paste(image, (100, 100))
    return background.rotate(angle, resample=Image.BICUBIC, fillcolor=(92, 88, 80)).filter(ImageFilter.GaussianBlur(0.7))


def license_back() -> None:
    card = Image.new("RGB", (1712, 1080), (236, 233, 226))
    draw = ImageDraw.Draw(card)
    draw.text((60, 40), "SAMPLE STATE  -  NOT A REAL DOCUMENT", fill=(60, 60, 60), font=font(44))
    barcode = zxingcpp.create_barcode(AAMVA, zxingcpp.BarcodeFormat.PDF417)
    symbol = Image.fromarray(barcode.to_image(scale=4)).convert("RGB")
    symbol = symbol.resize((1500, int(symbol.height * 1500 / symbol.width)), Image.NEAREST)
    card.paste(symbol, (106, 200))
    photo_like(card, 2.0).save(HERE / "license_back.jpg", quality=88)


def passport_page() -> None:
    page = Image.new("RGB", (1750, 1230), (238, 240, 232))
    draw = ImageDraw.Draw(page)
    draw.text((60, 40), "UTOPIA  PASSPORT  -  SPECIMEN, NOT A REAL DOCUMENT", fill=(50, 50, 70), font=font(44))
    draw.rectangle((60, 140, 470, 680), fill=(180, 180, 180))  # no face: plain box
    for i, text in enumerate(["Surname: SAMPLE", "Given names: TEST PERSON", "Nationality: UTOPIAN", "Expires: 09 APR 2031"]):
        draw.text((540, 170 + i * 80), text, fill=(30, 30, 30), font=font(40))
    line1, line2 = mrz()
    mono = font(58, mono=True)
    draw.text((60, 960), line1, fill=(10, 10, 10), font=mono)
    draw.text((60, 1060), line2, fill=(10, 10, 10), font=mono)
    photo_like(page, -1.5).save(HERE / "passport_page.jpg", quality=88)


if __name__ == "__main__":
    license_back()
    passport_page()
    print("MRZ:", *mrz(), sep="\n")
