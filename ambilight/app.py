#!/usr/bin/env python3
"""Linux desktop application for the RustRGB camera capture mode."""

import argparse
import json
import os
import re
import tkinter as tk
import webbrowser
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from tkinter import ttk
from urllib.parse import urlencode
from urllib.request import ProxyHandler, Request, build_opener

from capture import Camera, EdgeMap, HEIGHT, MAX_PIXELS, UdpOutput, WIDTH, camera_commands, camera_devices

CONFIG = Path(os.environ.get("XDG_CONFIG_HOME", Path.home() / ".config")) / "rustrgb" / "capture.json"
CORNERS = ("Top left", "Top right", "Bottom right", "Bottom left")
DEFAULT_REGION = [(12, 12), (WIDTH - 13, 12), (WIDTH - 13, HEIGHT - 13), (12, HEIGHT - 13)]
HOST = re.compile(r"[A-Za-z0-9.-]+(?::[0-9]{1,5})?")


def controller_settings(address, led_count=None):
    if not HOST.fullmatch(address):
        raise ValueError("Enter the controller’s IP address or local hostname.")
    opener = build_opener(ProxyHandler({}))
    with opener.open(f"http://{address}/json/settings", timeout=2) as response:
        data = json.load(response)
    if "capture_udp_port" not in data:
        raise ValueError("This controller firmware has no Camera capture mode.")
    if led_count is not None and data["led_count"] != led_count:
        form = Request(f"http://{address}/settings/leds", urlencode({"led_count": led_count}).encode())
        with opener.open(form, timeout=3) as response:
            response.read()
        with opener.open(f"http://{address}/json/settings", timeout=2) as response:
            data = json.load(response)
        if data["led_count"] != led_count:
            raise ValueError("The controller did not save the LED count.")
    return data


def saved_config():
    try:
        data = json.loads(CONFIG.read_text())
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


class App:
    def __init__(self, root, address=None):
        self.root = root
        root.title("RustRGB Camera Capture")
        root.configure(background="#f4eee6")
        root.resizable(False, False)
        style = ttk.Style(root)
        style.theme_use("clam")
        style.configure("TFrame", background="#f4eee6")
        style.configure("TLabel", background="#f4eee6", foreground="#272320")
        style.configure("Title.TLabel", font=("TkDefaultFont", 16, "bold"))
        style.configure("Status.TLabel", foreground="#374c54")
        style.configure("Accent.TButton", background="#245b70", foreground="#ffffff", padding=(12, 6))

        config = saved_config()
        devices = camera_devices()
        self.device = tk.StringVar(value=config.get("camera", devices[0] if devices else ""))
        self.address = tk.StringVar(value=address or config.get("controller", ""))
        self.count = tk.StringVar(value=config.get("leds", 270))
        self.start = tk.StringVar(value=config.get("start", CORNERS[0]))
        self.direction = tk.StringVar(value=config.get("direction", "Clockwise"))
        self.camera_status = tk.StringVar(value="Start preview to select the TV screen.")
        self.status = tk.StringVar(value="Enable Camera capture in the controller’s Settings.")
        self.camera = None
        self.sender = None
        self.future = None
        self.executor = ThreadPoolExecutor(max_workers=1)
        self.region = config.get("corners", DEFAULT_REGION)
        try:
            EdgeMap(self.region, 1)
        except (TypeError, ValueError):
            self.region = DEFAULT_REGION
        self.selection = None
        self.last_image = None
        self.photo = None
        self.next_check = None

        view = ttk.Frame(root, padding=20)
        view.grid()
        ttk.Label(view, text="Camera capture", style="Title.TLabel").grid(row=0, column=0, columnspan=2, sticky="w")
        preview = ttk.Frame(view, padding=(0, 12, 18, 0))
        preview.grid(row=1, column=0, sticky="n")
        self.canvas = tk.Canvas(preview, width=WIDTH, height=HEIGHT, background="#171b20", highlightthickness=0)
        self.canvas.grid(row=0, column=0, columnspan=3)
        self.image = self.canvas.create_image(0, 0, anchor="nw")
        self.canvas.bind("<Button-1>", self.pick_point)
        self.preview_button = ttk.Button(preview, text="Start preview", command=self.toggle_preview)
        self.preview_button.grid(row=1, column=0, padx=(0, 4), pady=8, sticky="w")
        ttk.Button(preview, text="Select screen", command=self.begin_selection).grid(row=1, column=1, pady=8)
        self.camera_list = ttk.Combobox(preview, textvariable=self.device, values=devices, width=14)
        self.camera_list.grid(row=1, column=2, padx=(4, 0), pady=8, sticky="e")
        ttk.Label(preview, textvariable=self.camera_status, wraplength=WIDTH).grid(row=2, column=0, columnspan=3, sticky="w")

        controls = ttk.Frame(view, padding=(0, 12, 0, 0))
        controls.grid(row=1, column=1, sticky="n")
        ttk.Label(controls, text="Controller IP or hostname").grid(row=0, column=0, columnspan=2, sticky="w")
        self.host_entry = ttk.Entry(controls, textvariable=self.address, width=27)
        self.host_entry.grid(row=1, column=0, columnspan=2, sticky="ew", pady=(3, 9))
        ttk.Label(controls, text="LED count").grid(row=2, column=0, sticky="w")
        self.count_field = ttk.Spinbox(controls, from_=1, to=MAX_PIXELS, textvariable=self.count, width=6)
        self.count_field.grid(row=3, column=0, sticky="w", pady=(3, 9))
        self.sync_button = ttk.Button(controls, text="Read from controller", command=lambda: self.probe("sync"))
        self.sync_button.grid(row=3, column=1, sticky="e", pady=(3, 9))
        ttk.Label(controls, text="First LED corner").grid(row=4, column=0, sticky="w")
        self.corner_field = ttk.Combobox(controls, textvariable=self.start, values=CORNERS, state="readonly")
        self.corner_field.grid(row=5, column=0, columnspan=2, sticky="ew", pady=(3, 9))
        ttk.Label(controls, text="Strip direction (facing TV)").grid(row=6, column=0, columnspan=2, sticky="w")
        self.direction_field = ttk.Combobox(controls, textvariable=self.direction, values=("Clockwise", "Counterclockwise"), state="readonly")
        self.direction_field.grid(row=7, column=0, columnspan=2, sticky="ew", pady=(3, 12))
        self.stream_button = ttk.Button(controls, text="Start sending", style="Accent.TButton", command=self.toggle_stream)
        self.stream_button.grid(row=8, column=0, columnspan=2, sticky="ew")
        self.save_count_button = ttk.Button(controls, text="Save LED count to controller", command=lambda: self.probe("save_count"))
        self.save_count_button.grid(row=9, column=0, columnspan=2, sticky="ew", pady=(6, 0))
        ttk.Button(controls, text="Open controller", command=self.open_controller).grid(row=10, column=0, columnspan=2, sticky="ew", pady=6)
        ttk.Label(view, textvariable=self.status, style="Status.TLabel", wraplength=610).grid(row=2, column=0, columnspan=2, sticky="w", pady=(12, 0))

        self.settings = (self.host_entry, self.camera_list, self.count_field, self.corner_field,
                         self.direction_field, self.sync_button, self.save_count_button)
        self.camera_list.bind("<Button-1>", lambda _: self.camera_list.configure(values=camera_devices()))
        root.protocol("WM_DELETE_WINDOW", self.close)
        self.tick()

    def save(self):
        try:
            CONFIG.parent.mkdir(parents=True, exist_ok=True)
            temporary = CONFIG.with_suffix(".tmp")
            temporary.write_text(json.dumps({
                "camera": self.device.get(), "controller": self.address.get().strip(),
                "leds": self.count.get(), "start": self.start.get(), "direction": self.direction.get(),
                "corners": self.region,
            }))
            temporary.replace(CONFIG)
        except OSError as error:
            self.status.set(f"Could not save local settings. {error}")

    def toggle_preview(self):
        if self.camera is not None:
            self.stop_stream()
            self.camera.close()
            self.camera = None
            self.selection = None
            self.canvas.itemconfigure(self.image, image="")
            self.photo = self.last_image = None
            self.camera_list.state(["!disabled"])
            self.preview_button.configure(text="Start preview")
            self.camera_status.set("Preview stopped.")
        elif self.device.get().strip():
            self.camera = Camera(camera_commands(self.device.get().strip()))
            self.camera_list.state(["disabled"])
            self.preview_button.configure(text="Stop preview")
            self.camera_status.set("Opening camera…")
        else:
            self.camera_status.set("Connect a webcam and select its /dev/video device.")

    def begin_selection(self):
        if self.sender:
            self.status.set("Stop sending before selecting another screen.")
        elif self.camera is not None and self.camera.frame is not None:
            self.selection = []
            self.camera_status.set("Select the top-left corner of the visible screen.")
        else:
            self.camera_status.set("Start the camera preview before selecting the screen.")

    def pick_point(self, event):
        if self.selection is None or not (0 <= event.x < WIDTH and 0 <= event.y < HEIGHT):
            return
        self.selection.append((event.x, event.y))
        if len(self.selection) < 4:
            self.camera_status.set(f"Select the {CORNERS[len(self.selection)].lower()} corner.")
        else:
            try:
                EdgeMap(self.selection, 1)
                self.region = self.selection
                self.save()
                self.camera_status.set("Screen selected.")
            except ValueError as error:
                self.camera_status.set(str(error))
            self.selection = None

    def draw(self):
        self.canvas.delete("guide")
        points = self.region if self.selection is None else self.selection
        if len(points) > 1:
            outline = points if self.selection is not None else [*points, points[0]]
            self.canvas.create_line(*[coordinate for point in outline for coordinate in point],
                                    fill="#63c8df", width=2, tags="guide")
        for index, (x, y) in enumerate(points):
            self.canvas.create_oval(x - 4, y - 4, x + 4, y + 4, fill="#63c8df", outline="", tags="guide")
            self.canvas.create_text(x, y - 9 if y > 20 else y + 9, text=str(index + 1), fill="#ffffff", tags="guide")

    def probe(self, purpose):
        if self.future is None:
            address = self.address.get().strip()
            count = None
            if purpose == "save_count":
                try:
                    count = int(self.count.get())
                except ValueError:
                    pass
                if count is None or not 1 <= count <= MAX_PIXELS:
                    self.status.set(f"Enter an LED count from 1 to {MAX_PIXELS}.")
                    return
            self.future = (purpose, address, self.executor.submit(controller_settings, address, count))
            if purpose != "health":
                self.status.set("Contacting controller…")

    def toggle_stream(self):
        if self.sender:
            self.stop_stream()
        elif self.camera is None or self.camera.frame is None or self.selection is not None:
            self.status.set("Start the preview and finish selecting the screen first.")
        else:
            self.probe("start")

    def use_probe(self, purpose, address, data):
        if purpose in ("sync", "save_count"):
            self.count.set(data["led_count"])
            self.save()
            self.status.set(f"Controller has {data['led_count']} LEDs." if purpose == "sync" else
                            f"Saved {data['led_count']} LEDs to the controller.")
        elif purpose == "start":
            if address != self.address.get().strip():
                raise ValueError("The controller address changed. Click Start sending again.")
            if self.camera is None or self.camera.frame is None or self.selection is not None:
                raise ValueError("Start the preview and finish selecting the screen first.")
            if not data["capture_enabled"]:
                raise ValueError("Enable Camera capture in Settings and click Save capture setting.")
            count = int(self.count.get())
            if count != data["led_count"]:
                raise ValueError(f"The controller has {data['led_count']} LEDs. Match its count before sending.")
            mapping = EdgeMap(self.region, count, CORNERS.index(self.start.get()),
                              self.direction.get() == "Counterclockwise")
            self.sender = UdpOutput(address.split(":", 1)[0], int(data["capture_udp_port"]), mapping)
            self.camera.send_error = ""
            self.camera.sender = self.sender
            self.next_check = self.root.after(500, lambda: self.probe("health"))
            for field in self.settings:
                field.state(["disabled"])
            self.stream_button.configure(text="Stop sending")
            self.status.set("Sending live colors. Turn on the backlight to display them.")
            self.save()
        elif self.sender:
            if not data["capture_enabled"] or int(self.count.get()) != data["led_count"]:
                self.stop_stream()
                self.status.set("The controller disabled capture or changed the LED count.")
            else:
                self.status.set("Live colors active" if data["capture_active"] else
                                "Waiting for live output. Check that the backlight is on.")
                if self.camera.send_error and not data["capture_active"]:
                    self.status.set(f"Could not send to the controller. {self.camera.send_error}")

    def stop_stream(self):
        if self.sender is not None:
            self.camera.sender = None
            self.sender.close()
            self.sender = None
            for field in self.settings:
                if field is not self.camera_list:
                    field.state(["!disabled"])
            self.stream_button.configure(text="Start sending")
            if self.next_check is not None:
                self.root.after_cancel(self.next_check)
                self.next_check = None
            self.status.set("Stopped sending. The controller returns to its previous light settings.")

    def tick(self):
        frame = self.camera.frame if self.camera else None
        if frame is not None and frame is not self.last_image:
            first = self.last_image is None
            self.last_image = frame
            self.photo = tk.PhotoImage(data=f"P6 {WIDTH} {HEIGHT} 255\n".encode() + frame, format="PPM")
            self.canvas.itemconfigure(self.image, image=self.photo)
            if first:
                self.camera_status.set("Preview ready. Select the four corners of your TV.")
        self.draw()
        if self.camera and not self.camera.thread.is_alive() and self.camera.error:
            self.stop_stream()
            self.camera_status.set(self.camera.error)
        if self.future is not None and self.future[2].done():
            purpose, address, future = self.future
            self.future = None
            try:
                self.use_probe(purpose, address, future.result())
            except (KeyError, OSError, ValueError) as error:
                self.status.set(f"Controller check failed. {error}")
            if purpose == "health" and self.sender:
                self.next_check = self.root.after(1800, lambda: self.probe("health"))
        self.root.after(33, self.tick)

    def open_controller(self):
        address = self.address.get().strip()
        if HOST.fullmatch(address):
            webbrowser.open(f"http://{address}/settings")
        else:
            self.status.set("Enter the controller’s IP address or local hostname.")

    def close(self):
        self.stop_stream()
        if self.camera:
            self.camera.close()
        self.save()
        self.executor.shutdown(wait=False, cancel_futures=True)
        self.root.destroy()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--controller", help="initial controller IP or local hostname")
    args = parser.parse_args()
    window = tk.Tk()
    App(window, args.controller)
    window.mainloop()
