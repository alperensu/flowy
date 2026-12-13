"""README ekran görüntülerini üretir.

Adımlar:
  1. FLOWY_README_DIR=<geçici klasör> cargo test -p flowy-app --test readme_shots
     (başsız yazılım çizici, uydurma veri; pencere açılmaz)
  2. python scripts/readme-shots.py <geçici klasör>   -> assets/readme/*.webp

Pillow gerekir (pip install pillow).
"""
import sys
from pathlib import Path
from PIL import Image

OUT = Path(__file__).resolve().parent.parent / "assets" / "readme"

# ad: (kaynak dosya, kırpma kutusu ya da None)
SHOTS = {
    "home": ("home", None),
    "onboarding": ("onboarding", None),
    "playlist": ("playlist", None),
    "now-playing": ("now-playing", None),
    "chords": ("chords", None),
    "queue": ("queue", None),
    "palette": ("palette", None),
    "artist": ("artist", None),
    "settings-audio": ("settings-audio-tall", (244, 672, 1440, 1466)),
    "settings-appearance": ("settings-appearance-tall", (244, 672, 1440, 1300)),
}


def main(src: str) -> None:
    OUT.mkdir(parents=True, exist_ok=True)
    for name, (file, box) in SHOTS.items():
        with Image.open(Path(src) / f"{file}.png") as im:
            img = im.convert("RGB")
        if box:
            img = img.crop(box)
        dst = OUT / f"{name}.webp"
        img.save(dst, "WEBP", quality=92, method=6)
        print(f"{dst.name}: {img.size[0]}x{img.size[1]} {dst.stat().st_size // 1024} KB")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        print(f"Kullanım: python {Path(sys.argv[0]).name} <ekran görüntüsü klasörü>", file=sys.stderr)
        sys.exit(2)
    main(sys.argv[1])
