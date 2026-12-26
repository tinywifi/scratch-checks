# /// script
# dependencies = ["resvg-py==0.6.0", "pillow==13.0.0"]
# ///
"""Renders the drawings beside this file: uv run packaging/icon/render.py"""

import io
import struct
from pathlib import Path

import resvg_py
from PIL import Image

HERE = Path(__file__).parent
ICO_SIZES = [16, 20, 24, 32, 40, 48, 64, 256]
# The main drawing has too much detail for the smallest sizes.
TUNED = {16: "hoardling-16.svg", 20: "hoardling-20.svg", 24: "hoardling-24.svg"}


def render(name, size):
    data = resvg_py.svg_to_bytes(svg_path=str(HERE / name), width=size, height=size)
    return Image.open(io.BytesIO(bytes(data))).convert("RGBA")


def ico_frame(size):
    # Older icon readers only understand PNG frames at 256 pixels.
    out = io.BytesIO()
    render(TUNED.get(size, "hoardling.svg"), size).save(
        out, "ICO", sizes=[(size, size)], bitmap_format="png" if size == 256 else "bmp"
    )
    data = out.getvalue()
    return data[6:18], data[22:]


def write_ico(path):
    frames = [ico_frame(size) for size in ICO_SIZES]
    offset = 6 + 16 * len(frames)
    head = struct.pack("<HHH", 0, 1, len(frames))
    for entry, image in frames:
        head += entry + struct.pack("<I", offset)
        offset += len(image)
    path.write_bytes(head + b"".join(image for _, image in frames))


def write_iconset(folder):
    folder.mkdir(exist_ok=True)
    for points in (16, 32, 128, 256, 512):
        for scale, suffix in ((1, ""), (2, "@2x")):
            size = points * scale
            name = "hoardling-macos-16.svg" if size == 16 else "hoardling-macos.svg"
            render(name, size).save(folder / f"icon_{points}x{points}{suffix}.png", optimize=True)


write_ico(HERE / "hoardling.ico")
write_iconset(HERE / "hoardling.iconset")
# The Windows tray shows one of these, by the scaling of the display.
for size in (16, 20, 24, 32):
    name = TUNED.get(size, "hoardling.svg")
    render(name, size).save(HERE / f"hoardling-{size}.png", optimize=True)
render("hoardling-template.svg", 18).save(HERE / "hoardlingTemplate.png", optimize=True)
render("hoardling-template.svg", 36).save(HERE / "hoardlingTemplate@2x.png", optimize=True)
