from pathlib import Path

from PIL import Image, ImageDraw


ASSETS = Path(__file__).resolve().parents[1] / "assets"
SOURCE = ASSETS / "fast_white.png"


def main():
    logo = Image.open(SOURCE).convert("RGB")
    logo = logo.resize((256, 256), Image.Resampling.LANCZOS)
    logo.save(ASSETS / "fastlang.png", format="PNG", optimize=True)
    logo.save(
        ASSETS / "fastlang.ico",
        format="ICO",
        sizes=[(16, 16), (24, 24), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )

    logo.resize((55, 55), Image.Resampling.LANCZOS).save(
        ASSETS / "wizard_small.bmp", format="BMP"
    )

    banner = Image.new("RGB", (164, 314), (255, 255, 255))
    draw = ImageDraw.Draw(banner)
    draw.rectangle((0, 0, 163, 9), fill=(252, 179, 1))
    draw.rectangle((0, 304, 163, 313), fill=(252, 179, 1))
    banner.paste(logo.resize((148, 148), Image.Resampling.LANCZOS), (8, 83))
    banner.save(ASSETS / "wizard_banner.bmp", format="BMP")


if __name__ == "__main__":
    main()