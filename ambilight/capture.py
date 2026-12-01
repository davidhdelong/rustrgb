"""Camera frames, screen-edge sampling, and the RustRGB UDP stream."""

import math
import secrets
import socket
import struct
import subprocess
import tempfile
import threading
from pathlib import Path

WIDTH, HEIGHT = 320, 240
MAX_PIXELS = 387
FRAME_SIZE = WIDTH * HEIGHT * 3
GAMMA = bytes(round(255 * (value / 255) ** 2.2) for value in range(256))
UNIT_CORNERS = ((0, 0), (1, 0), (1, 1), (0, 1))


def camera_devices():
    return sorted(str(path) for path in Path("/dev").glob("video[0-9]*"))


class EdgeMap:
    """Project edge samples from a selected screen quadrilateral into the camera image."""

    def __init__(self, corners, count, start=0, reverse=False):
        if not 1 <= count <= MAX_PIXELS or not 0 <= start < 4:
            raise ValueError(f"LED count must be between 1 and {MAX_PIXELS}.")
        if len(corners) != 4 or any(not (0 <= x < WIDTH and 0 <= y < HEIGHT) for x, y in corners):
            raise ValueError("Select all four corners inside the preview.")
        edges = [(corners[(i + 1) % 4][0] - x, corners[(i + 1) % 4][1] - y)
                 for i, (x, y) in enumerate(corners)]
        turns = [a * edges[(i + 1) % 4][1] - b * edges[(i + 1) % 4][0]
                 for i, (a, b) in enumerate(edges)]
        if min(turns) < 25:
            raise ValueError("Select top-left, top-right, bottom-right, then bottom-left.")

        (x0, y0), (x1, y1), (x2, y2), (x3, y3) = corners
        dx1, dx2 = x1 - x2, x3 - x2
        dy1, dy2 = y1 - y2, y3 - y2
        sx, sy = x0 - x1 + x2 - x3, y0 - y1 + y2 - y3
        determinant = dx1 * dy2 - dx2 * dy1
        g = (sx * dy2 - dx2 * sy) / determinant
        h = (dx1 * sy - sx * dy1) / determinant
        ax, bx = x1 - x0 + g * x1, x3 - x0 + h * x3
        ay, by = y1 - y0 + g * y1, y3 - y0 + h * y3

        def offset(u, v):
            scale = 1 + g * u + h * v
            x = min(WIDTH - 1, max(0, round((ax * u + bx * v + x0) / scale)))
            y = min(HEIGHT - 1, max(0, round((ay * u + by * v + y0) / scale)))
            return (y * WIDTH + x) * 3

        lengths = [math.hypot(*edge) for edge in edges]
        horizontal = (lengths[0] + lengths[2]) / 2
        vertical = (lengths[1] + lengths[3]) / 2
        portions = [count * length / (2 * (horizontal + vertical))
                    for length in (horizontal, vertical, horizontal, vertical)]
        counts = [int(portion) for portion in portions]
        for side in sorted(range(4), key=lambda side: portions[side] - counts[side], reverse=True)[:count - sum(counts)]:
            counts[side] += 1

        self.offsets = []
        direction = -1 if reverse else 1
        for step in range(4):
            first = (start + direction * step) % 4
            last = (first + direction) % 4
            side = min(first, last) if abs(first - last) == 1 else 3
            n = counts[side]
            u, v = UNIT_CORNERS[first]
            end_u, end_v = UNIT_CORNERS[last]
            for i in range(n):
                a, b = end_u - u, end_v - v
                # Sample several points inside the visible screen instead of its bezel.
                self.offsets.append(tuple(
                    offset(u + a * (i + along) / n + (inset * (1 - 2 * u) if a == 0 else 0),
                           v + b * (i + along) / n + (inset * (1 - 2 * v) if b == 0 else 0))
                    for inset in (0.03, 0.065, 0.10)
                    for along in (0.22, 0.5, 0.78)
                ))

    def sample(self, frame):
        rgb = bytearray(len(self.offsets) * 3)
        for index, points in enumerate(self.offsets):
            for channel in range(3):
                rgb[index * 3 + channel] = GAMMA[sum(frame[p + channel] for p in points) // len(points)]
        return rgb


class UdpOutput:
    def __init__(self, address, port, mapping):
        self.mapping = mapping
        self.session = secrets.randbits(32)
        self.sequence = 0
        self.lock = threading.Lock()
        self.socket = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
        try:
            self.socket.connect((address, port))
            self.socket.setblocking(False)
        except BaseException:
            self.socket.close()
            raise

    def _packet(self, payload=b""):
        self.sequence = (self.sequence + 1) & 0xFFFFFFFF
        return struct.pack("!4sII", b"RGB1", self.session, self.sequence) + payload

    def send(self, frame):
        payload = self.mapping.sample(frame)
        with self.lock:
            if self.socket is not None:
                try:
                    self.socket.send(self._packet(payload))
                except BlockingIOError:
                    pass

    def close(self):
        with self.lock:
            if self.socket is not None:
                try:
                    self.socket.send(self._packet())
                except OSError:
                    pass  # The receiver also times out when the sender disappears.
                finally:
                    self.socket.close()
                    self.socket = None


def camera_commands(device):
    base = ["ffmpeg", "-nostdin", "-hide_banner", "-loglevel", "error", "-f", "v4l2"]
    output = ["-an", "-filter_threads", "1", "-vf", f"scale={WIDTH}:{HEIGHT}:flags=fast_bilinear:force_original_aspect_ratio=decrease,"
              f"pad={WIDTH}:{HEIGHT}:(ow-iw)/2:(oh-ih)/2",
              "-fps_mode", "passthrough", "-threads", "1", "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"]
    formats = [["-input_format", "mjpeg", "-video_size", "640x480", "-framerate", "30"], []]
    return [base + options + ["-i", device] + output for options in formats]


class Camera:
    def __init__(self, commands):
        self.frame = None
        self.sender = None
        self.error = ""
        self.send_error = ""
        self.lock = threading.Lock()
        self.stopping = False
        self.process = None
        self.thread = threading.Thread(target=self._run, args=(commands,), daemon=True)
        self.thread.start()

    def _run(self, commands):
        for command in commands:
            try:
                with tempfile.TemporaryFile() as diagnostics:
                    with self.lock:
                        if self.stopping:
                            return
                        self.process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=diagnostics)
                        process = self.process
                    with process.stdout:
                        while frame := process.stdout.read(FRAME_SIZE):
                            if len(frame) != FRAME_SIZE or self.stopping:
                                break
                            self.error = ""
                            self.frame = frame
                            sender = self.sender
                            if sender is not None:
                                try:
                                    sender.send(frame)
                                except OSError as error:
                                    self.send_error = str(error)
                    if process.poll() is None:
                        process.terminate()
                    process.wait()
                    if self.stopping:
                        return
                    diagnostics.seek(0)
                    detail = diagnostics.read(512).decode(errors="replace").strip()
                    self.error = detail.splitlines()[0] if detail else "The camera stopped sending video."
                    if self.frame is not None:
                        return
            except OSError as error:
                if not self.stopping:
                    self.error = str(error)
                return

    def close(self):
        with self.lock:
            self.stopping = True
            process = self.process
            if process is not None and process.poll() is None:
                process.terminate()
