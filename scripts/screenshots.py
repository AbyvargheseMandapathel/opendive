"""Regenerate the README screenshots in docs/images.

Needs: Microsoft Edge, Python with Pillow, and the Vite dev server running
(`npm run dev`). The UI has a `?demo=<name>` mode that fills it with sample data,
so nothing here touches the real app, your screen or your settings.

    python scripts/screenshots.py
"""
import os
import subprocess
import tempfile
from PIL import Image, ImageDraw

EDGE = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"
BASE = "http://localhost:1420/"
OUT = os.path.join(os.path.dirname(__file__), "..", "docs", "images")
SHOTS = {"home": "none", "instant": "instant", "plan": "plan", "confirm": "confirm",
         "settings": "settings", "listening": "listening", "error": "error"}


def shoot(url, path, w, h, scheme):
    # Edge's blink setting: 0 = dark, 1 = light.
    subprocess.run([EDGE, "--headless=new", "--disable-gpu", "--hide-scrollbars",
                    "--default-background-color=00000000", "--force-device-scale-factor=2",
                    f"--window-size={w},{h}", "--virtual-time-budget=4000",
                    f"--blink-settings=preferredColorScheme={0 if scheme == 'dark' else 1}",
                    f"--screenshot={path}", url], check=True, capture_output=True)


def trim(im):
    return im.crop(im.split()[3].point(lambda a: 255 if a > 70 else 0).getbbox())


def backdrop(w, h, dark):
    top, bot = ((22, 24, 42), (58, 50, 120)) if dark else ((196, 206, 255), (236, 226, 255))
    bg = Image.new("RGB", (w, h))
    d = ImageDraw.Draw(bg)
    for y in range(h):
        t = y / h
        d.line([(0, y), (w, y)], fill=tuple(int(top[i] + (bot[i] - top[i]) * t) for i in range(3)))
    return bg.convert("RGBA")


def hang(card, w, h, pad=56):
    """Place a panel flush against the top edge of a backdrop, like the notch on a screen."""
    bg = backdrop(w, h, True)
    bg.alpha_composite(card, ((w - card.width) // 2, 0))
    return bg


def main():
    os.makedirs(OUT, exist_ok=True)
    for f in os.listdir(OUT):
        if f.endswith("-light.png"):
            os.remove(os.path.join(OUT, f))  # the notch is always dark
    tmp = tempfile.mkdtemp()
    cards = {}
    for name, demo in SHOTS.items():
        raw = os.path.join(tmp, f"{name}.png")
        shoot(f"{BASE}?demo={demo}", raw, 392, 900, "dark")
        card = trim(Image.open(raw).convert("RGBA"))
        cards[name] = card
        hang(card, card.width + 160, card.height + 56).convert("RGB").save(os.path.join(OUT, f"{name}-dark.png"))
    # The collapsed pill in each state.
    pills = []
    for demo in ("pillidle", "pilllisten", "pillwork", "pilldone"):
        raw = os.path.join(tmp, f"{demo}.png")
        shoot(f"{BASE}?demo={demo}", raw, 460, 120, "dark")
        pills.append(trim(Image.open(raw).convert("RGBA")))
    W, H = max(p.width for p in pills) + 160, sum(p.height + 36 for p in pills) + 20
    strip = backdrop(W, H, True)
    y = 0
    for p in pills:
        strip.alpha_composite(p, ((W - p.width) // 2, y))
        y += p.height + 36
    strip.convert("RGB").save(os.path.join(OUT, "pill-states.png"))
    # The mark in each state.
    raw = os.path.join(tmp, "states.png")
    shoot(f"{BASE}?demo=states", raw, 800, 130, "dark")
    trim(Image.open(raw).convert("RGBA")).convert("RGB").save(os.path.join(OUT, "states-dark.png"))
    # Hero: three panels hanging from one top edge.
    row = [cards["home"], cards["plan"], cards["settings"]]
    gap, pad = 64, 72
    W = sum(c.width for c in row) + gap * 2 + pad * 2
    H = max(c.height for c in row) + 72
    hero = backdrop(W, H, True)
    x = pad
    for c in row:
        hero.alpha_composite(c, (x, 0))
        x += c.width + gap
    hero.convert("RGB").resize((W // 2, H // 2), Image.LANCZOS).save(os.path.join(OUT, "hero.png"))
    print("wrote", len(os.listdir(OUT)), "images to", os.path.abspath(OUT))


if __name__ == "__main__":
    main()
