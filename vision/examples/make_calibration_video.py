"""Create the offline 1080p calibration reel with Pillow and FFmpeg."""
from pathlib import Path
import subprocess
import tempfile

from PIL import Image, ImageDraw, ImageFont

WIDTH, HEIGHT = 1920, 1080
SECONDS = 3
OUTPUT = Path(__file__).resolve().parents[1] / "assets" / "calibration.mp4"


def patterns():
    for name, color in [("Black", "#000"), ("White", "#fff")]:
        yield name, Image.new("RGB", (WIDTH, HEIGHT), color)

    image = Image.new("RGB", (WIDTH, HEIGHT))
    draw = ImageDraw.Draw(image)
    for inset in (12, 48):
        draw.rectangle((inset, inset, WIDTH - inset - 1, HEIGHT - inset - 1), outline="white", width=5)
    yield "Screen boundary", image

    image = Image.new("RGB", (WIDTH, HEIGHT))
    draw = ImageDraw.Draw(image)
    for y in range(8):
        for x in range(12):
            if (x + y) % 2 == 0:
                draw.rectangle((x * 160, y * 135, (x + 1) * 160 - 1, (y + 1) * 135 - 1), fill="white")
    yield "Checkerboard", image

    for index in range(9):
        x, y = index % 3, index // 3
        cx, cy = (0.08 + 0.42 * x) * WIDTH, (0.08 + 0.42 * y) * HEIGHT
        image = Image.new("RGB", (WIDTH, HEIGHT))
        ImageDraw.Draw(image).ellipse((cx - 22, cy - 22, cx + 22, cy + 22), fill="white")
        yield f"Marker {index + 1} of 9", image

    for vertical in (True, False):
        axis = "X" if vertical else "Y"
        length = WIDTH if vertical else HEIGHT
        for bit in range(7, -1, -1):
            for inverse in (False, True):
                image = Image.new("RGB", (WIDTH, HEIGHT))
                draw = ImageDraw.Draw(image)
                for stripe in range(256):
                    lit = bool((stripe ^ (stripe >> 1)) & (1 << bit))
                    if lit != inverse:
                        a = round(length * stripe / 256)
                        b = round(length * (stripe + 1) / 256) - 1
                        rectangle = (a, 0, b, HEIGHT - 1) if vertical else (0, a, WIDTH - 1, b)
                        draw.rectangle(rectangle, fill="white")
                yield f"Gray code {axis} bit {bit}" + (" inverse" if inverse else ""), image

    image = Image.new("RGB", (WIDTH, HEIGHT))
    draw = ImageDraw.Draw(image)
    for i in range(16):
        level = 17 * i
        draw.rectangle((i * 120, 0, (i + 1) * 120 - 1, HEIGHT - 1), fill=(level,) * 3)
    yield "Grayscale ramp", image
    for name, rgb in [("Red", (188, 0, 0)), ("Green", (0, 188, 0)), ("Blue", (0, 0, 188))]:
        yield name + " reference", Image.new("RGB", (WIDTH, HEIGHT), rgb)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        directory = Path(folder)
        script = []
        font = ImageFont.load_default(size=24)
        for index, (name, image) in enumerate(patterns(), 1):
            label = f"{index:02d}  {name}"
            draw = ImageDraw.Draw(image)
            draw.rectangle((24, 24, 40 + draw.textlength(label, font=font), 61), fill="black")
            draw.text((32, 27), label, font=font, fill="white")
            filename = f"{index:02d}.png"
            image.save(directory / filename)
            script.extend([f"file '{filename}'", f"duration {SECONDS}"])
        script.append(f"file '{filename}'")
        (directory / "frames.txt").write_text("\n".join(script) + "\n")
        subprocess.run(
            [
                "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
                "-f", "concat", "-safe", "1", "-i", "frames.txt",
                "-vf", "fps=24,scale=out_color_matrix=bt709", "-t", str(index * SECONDS),
                "-c:v", "libx264", "-preset", "veryfast", "-crf", "18",
                "-profile:v", "high", "-pix_fmt", "yuv420p",
                "-colorspace", "bt709", "-color_primaries", "bt709", "-color_trc", "bt709",
                "-movflags", "+faststart", str(OUTPUT),
            ],
            cwd=directory,
            check=True,
        )
