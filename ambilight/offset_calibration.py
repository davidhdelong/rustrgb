#!/usr/bin/env python3
"""Measure screen-to-backlight timing with a webcam and an independent TV test page."""

import argparse
import json
import socket
import tkinter as tk
from pathlib import Path
from tkinter import ttk
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from statistics import median
from threading import Thread
from time import monotonic
from types import SimpleNamespace
from urllib.request import urlopen

from app import controller_settings, saved_config
from capture import Camera, HEIGHT, WIDTH, UdpOutput, camera_commands, camera_devices

PERIOD = 0.8
FLASHES = 12
PAGE = b"""<!doctype html><meta name="viewport" content="width=device-width">
<title>Cinema Sync offset calibration</title>
<style>html,body{background:#101010;color:#eee;font:22px sans-serif;margin:0;height:100%}
#patch{position:fixed;left:38%;top:38%;width:24%;height:24%;background:#101010}
#status{padding:25px}</style><div id="status">Waiting for the laptop calibration.</div>
<div id="patch"></div><script>
const status=document.getElementById("status"), patch=document.getElementById("patch");
const ask=path=>fetch(path,{cache:"no-store"}).then(response=>response.json());
async function calibrate(){
 for(;;){
  try{
   const schedule=await ask("/schedule");
   if(!schedule) {await new Promise(r=>setTimeout(r,180));continue;}
   let best=Infinity, delta=0;
   for(let i=0;i<6;i++){
    const before=performance.now()/1000, server=await ask("/clock"), after=performance.now()/1000;
    if(after-before<best){best=after-before;delta=server-(before+after)/2;}
   }
   status.textContent="Calibration running";
   await new Promise(resolve=>{
    function draw(){
     const tick=Math.floor((performance.now()/1000+delta-schedule.start)/schedule.period);
     patch.style.background=tick>=0&&tick<schedule.flashes&&tick%2===0?"#fff":"#101010";
     if(tick>=schedule.flashes) resolve();else requestAnimationFrame(draw);
    }
    requestAnimationFrame(draw);
   });
   status.textContent="Finished. Check the result on the laptop.";
  }catch(error){status.textContent="Waiting for the laptop connection.";}
  await new Promise(r=>setTimeout(r,300));
 }
}
calibrate();
</script>"""


def crossings(samples, channel):
    values = sorted(row[channel] for row in samples)
    low, high = values[len(values) // 10], values[len(values) * 9 // 10]
    if high - low < 12:
        raise ValueError("Weak flash contrast. Reposition the webcam or move the sample boxes.")
    cutoff = (low + high) / 2
    result = []
    for left, right in zip(samples, samples[1:]):
        a, b = left[channel], right[channel]
        if (a >= cutoff) != (b >= cutoff) and right[0] - left[0] <= 0.13:
            when = left[0] + (right[0] - left[0]) * (cutoff - a) / (b - a)
            result.append((when, b > a))
    return result


def measure(samples, start):
    if len(samples) < 40:
        raise ValueError("Too few camera frames to measure the offset.")
    screen, wall = crossings(samples, 1), crossings(samples, 2)
    delays = []
    for index in range(FLASHES):
        time = start + index * PERIOD
        rising = index % 2 == 0
        matches = [[t for t, up in edges if up == rising and abs(t - time) < 0.37]
                   for edges in (screen, wall)]
        if all(len(found) == 1 for found in matches):
            delays.append((matches[1][0] - matches[0][0]) * 1000)
    if len(delays) < 6:
        raise ValueError("Too few matching flashes. Check that both the TV patch and LED reflection are visible.")
    center = median(delays)
    spread = median(abs(delay - center) for delay in delays)
    if spread > 65:
        raise ValueError("Timing varied too much. Try again with fewer reflections or a steadier camera.")
    return int(round(center / 25) * 25), round(spread), len(delays)


def brightness(frame, x, y):
    samples = [
        (row * WIDTH + column) * 3
        for row in range(max(0, y - 6), min(HEIGHT, y + 7), 2)
        for column in range(max(0, x - 6), min(WIDTH, x + 7), 2)
    ]
    return sum(sum(frame[index:index + 3]) for index in samples) / (3 * len(samples))


class Calibration:
    def __init__(self, root, camera, controller, bind, port):
        self.root, self.controller = root, controller
        self.camera = None
        self.camera_choices = {}
        self.old_frame = None
        self.points = []
        self.samples = []
        self.schedule = None
        self.output = None
        self.next_send = 0
        self.page_seen = False
        root.title("Cinema Sync Offset Calibration")
        self.instructions = tk.StringVar(value="Select a camera and start its preview.")
        camera_controls = ttk.Frame(root, padding=(12, 8))
        camera_controls.pack(fill="x")
        ttk.Label(camera_controls, text="Camera").pack(anchor="w")
        self.camera_select = ttk.Combobox(camera_controls, state="readonly", width=46)
        self.camera_select.pack(fill="x", pady=(3, 6))
        self.camera_select.bind("<<ComboboxSelected>>", lambda _event: self.stop_preview())
        self.preview_button = ttk.Button(camera_controls, text="Start preview", command=self.toggle_preview)
        self.preview_button.pack(side="left")
        self.refresh_button = ttk.Button(camera_controls, text="Refresh cameras", command=self.refresh_cameras)
        self.refresh_button.pack(side="left", padx=8)
        self.refresh_cameras(preferred=camera)
        tk.Label(root, textvariable=self.instructions, wraplength=450).pack(padx=12, pady=8)
        self.preview = tk.Canvas(root, width=WIDTH, height=HEIGHT, highlightthickness=0)
        self.preview.pack()
        self.image = self.preview.create_image(0, 0, anchor="nw")
        self.preview.bind("<Button-1>", self.select)
        self.run_button = tk.Button(root, text="Run calibration", command=self.start)
        self.run_button.pack(pady=8)

        owner = self

        class Handler(BaseHTTPRequestHandler):
            def do_GET(self):
                if self.path == "/":
                    self.reply(PAGE, "text/html; charset=utf-8")
                elif self.path == "/clock":
                    self.reply(json.dumps(monotonic()).encode(), "application/json")
                elif self.path == "/schedule":
                    owner.page_seen = True
                    self.reply(json.dumps(owner.schedule).encode(), "application/json")
                else:
                    self.send_error(404)

            def reply(self, data, kind):
                self.send_response(200)
                self.send_header("Content-Type", kind)
                self.send_header("Content-Length", str(len(data)))
                self.send_header("Cache-Control", "no-store")
                self.end_headers()
                self.wfile.write(data)

            def log_message(self, *_):
                pass

        self.server = ThreadingHTTPServer((bind, port), Handler)
        Thread(target=self.server.serve_forever, daemon=True).start()
        address = f"http://{bind}:{self.server.server_port}"
        tk.Label(root, text=f"Open on the Fire TV: {address}").pack(padx=12, pady=(0, 10))
        print(f"Open on the Fire TV: {address}", flush=True)
        root.protocol("WM_DELETE_WINDOW", self.close)
        self.tick()

    def refresh_cameras(self, preferred=None):
        current = preferred or self.camera_choices.get(self.camera_select.get())
        choices = {}
        for device in camera_devices():
            try:
                name = (Path("/sys/class/video4linux") / Path(device).name / "name").read_text().strip()
            except OSError:
                name = "Camera"
            choices[f"{name} ({device})"] = device
        if preferred and preferred not in choices.values():
            choices[preferred] = preferred
        self.camera_choices = choices
        self.camera_select.configure(values=list(choices))
        selected = next((label for label, device in choices.items() if device == current), next(iter(choices), ""))
        self.camera_select.set(selected)
        if self.camera and choices.get(selected) != current:
            self.stop_preview()
        self.preview_button.configure(state="normal" if choices else "disabled")
        if not choices:
            self.instructions.set("No camera found. Connect one and click Refresh cameras.")

    def toggle_preview(self):
        if self.schedule:
            return
        if self.camera:
            self.stop_preview()
            return
        device = self.camera_choices.get(self.camera_select.get())
        if device:
            self.camera = Camera(camera_commands(device))
            self.preview_button.configure(text="Stop preview")
            self.instructions.set("Opening camera…")

    def stop_preview(self, message="Select a camera and start its preview."):
        if self.camera:
            self.camera.close()
            self.camera = None
        self.old_frame = None
        self.preview.itemconfigure(self.image, image="")
        self.points.clear()
        self.preview.delete("samples")
        self.preview_button.configure(text="Start preview")
        self.instructions.set(message)

    def select(self, event):
        if self.schedule or not self.camera or self.camera.frame is None:
            return
        if len(self.points) == 2:
            self.points.clear()
            self.preview.delete("samples")
        self.points.append((event.x, event.y))
        self.preview.create_rectangle(event.x - 6, event.y - 6, event.x + 6, event.y + 6,
                                      outline="cyan" if len(self.points) == 1 else "orange",
                                      width=2, tags="samples")
        self.instructions.set("Now click the wall reflection." if len(self.points) == 1
                              else "With Plex stopped and the test page open on the Fire TV, run calibration.")

    def start(self):
        if self.schedule:
            return
        if not self.page_seen or len(self.points) != 2 or not self.camera or self.camera.frame is None:
            self.instructions.set("Open the Fire TV test page and select both sample boxes first.")
            return
        try:
            settings = controller_settings(self.controller)
            if not settings["capture_enabled"] or settings.get("capture_active"):
                raise ValueError("Enable Camera capture on the backlight and stop any active lighting stream.")
            with urlopen(f"http://{self.controller}/json/state", timeout=2) as response:
                state = json.load(response)
            if not (state.get("on") and state.get("seg", [{}])[0].get("on", True)):
                raise ValueError("Turn the backlight on.")
            count = settings["led_count"]
            self.output = UdpOutput(self.controller.split(":", 1)[0], settings["capture_udp_port"],
                                    SimpleNamespace(sample=lambda colors: colors))
            self.led_colors = (bytes(3 * count), bytes((96, 96, 96)) * count)
        except (OSError, ValueError, KeyError) as error:
            self.instructions.set(str(error))
            return
        self.samples.clear()
        self.schedule = {"start": monotonic() + 2.5, "period": PERIOD, "flashes": FLASHES}
        for control in (self.run_button, self.camera_select, self.preview_button, self.refresh_button):
            control.configure(state="disabled")
        self.instructions.set("Measuring flashes. Keep the camera still.")

    def tick(self):
        frame = self.camera.frame if self.camera else None
        now = monotonic()
        if self.camera and not self.camera.thread.is_alive():
            error = self.camera.error or "The camera stopped."
            if self.schedule:
                self.finish(error)
            self.stop_preview(error)
        elif frame is not None and frame is not self.old_frame:
            if self.old_frame is None:
                self.instructions.set("Preview ready. Click the center of the TV, then an LED-lit wall patch.")
            self.old_frame = frame
            if self.schedule:
                self.samples.append((now, *(brightness(frame, *point) for point in self.points)))
            self.photo = tk.PhotoImage(data=f"P6 {WIDTH} {HEIGHT} 255\n".encode() + frame, format="PPM")
            self.preview.itemconfigure(self.image, image=self.photo)
        if self.schedule:
            start = self.schedule["start"]
            try:
                if now >= start + FLASHES * PERIOD + 0.4:
                    offset, spread, count = measure(self.samples, start)
                    self.finish(f"Suggested Cinema Sync offset {offset:+d} ms · {count} paired flashes · {spread} ms spread")
                elif now >= self.next_send:
                    index = int((now - start) // PERIOD)
                    high = 0 <= index < FLASHES and index % 2 == 0
                    self.output.send(self.led_colors[high])
                    self.next_send = now + 0.025
            except (OSError, ValueError) as error:
                self.finish(str(error))
        self.root.after(8, self.tick)

    def finish(self, message):
        self.schedule = None
        if self.output:
            self.output.close()
            self.output = None
        self.instructions.set(message)
        self.run_button.configure(state="normal")
        self.camera_select.configure(state="readonly")
        self.preview_button.configure(state="normal" if self.camera_choices else "disabled")
        self.refresh_button.configure(state="normal")

    def close(self):
        self.finish("")
        if self.camera:
            self.camera.close()
        self.server.shutdown()
        self.server.server_close()
        self.root.destroy()


def main():
    config = saved_config()
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--controller", default=config.get("controller"))
    parser.add_argument("--camera", default=config.get("camera") or next(iter(camera_devices()), None))
    parser.add_argument("--bind", help="Laptop LAN IP; defaults to the route toward the controller")
    parser.add_argument("--port", type=int, default=8890)
    args = parser.parse_args()
    if not args.controller:
        parser.error("Supply --controller if no controller configuration is available.")
    if not args.bind:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
            route.connect((args.controller.split(":", 1)[0], 19447))
            args.bind = route.getsockname()[0]
    root = tk.Tk()
    Calibration(root, args.camera, args.controller, args.bind, args.port)
    root.mainloop()


if __name__ == "__main__":
    main()
