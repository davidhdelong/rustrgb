const $ = id => document.getElementById(id);
let devices = [];
let mode;
let epoch = 0;
let canLockColor = false;
let lockingColor = false;
let measuredLock;
let captureFormats = [];
const captureForm = $("capture-config");
const activePath = () => mode?.capture?.device;
const isActive = device => activePath() === device.device || device.stable_paths.includes(activePath());

async function request(path, options) {
  const response = await fetch(path, options);
  if (!response.ok) {
    const error = await response.json().catch(() => ({}));
    throw new Error(error.error || `Camera request failed (${response.status})`);
  }
  return response;
}

function downloadConfig(config, filename) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(config, null, 2) + "\n"], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}

function formatInterval(interval) {
  const fps = ([numerator, denominator]) => numerator ? `${(denominator / numerator).toFixed(2)} FPS` : "unspecified";
  if (interval.kind === "discrete") return fps(interval.seconds);
  if (interval.kind === "range") return `${fps(interval.max)}–${fps(interval.min)}`;
  return interval.description;
}

function showFormat(format) {
  const details = document.createElement("details");
  const title = document.createElement("summary");
  title.textContent = format.fourcc;
  details.append(title);
  const list = document.createElement("ul");
  for (const size of format.sizes) {
    const item = document.createElement("li");
    if (size.kind === "discrete") {
      const rates = size.intervals.map(formatInterval);
      item.textContent = `${size.size.join(" × ")}${rates.length ? " · " + rates.join(", ") : ""}`;
    } else if (size.kind === "range") {
      item.textContent = `${size.min.join(" × ")} to ${size.max.join(" × ")} · step ${size.step.join(" × ")}`;
    } else item.textContent = size.description;
    list.append(item);
  }
  details.append(list);
  return details;
}

function fillSuggestions(id, values) {
  $(id).replaceChildren(...Array.from(new Set(values), value => new Option(String(value), String(value))));
}

function suggestRates() {
  const format = captureFormats.find(format => format.fourcc === $("capture-format").value);
  const width = $("capture-width").valueAsNumber;
  const height = $("capture-height").valueAsNumber;
  const size = format?.sizes.find(mode => mode.kind === "discrete"
    && mode.size[0] === width && mode.size[1] === height);
  const rates = size?.intervals.filter(interval => interval.kind === "discrete")
    .map(({seconds: [num, den]}) => den / num)
    .filter(fps => Number.isInteger(fps) && fps > 0 && fps <= 120) || [];
  fillSuggestions("capture-rates", rates);
  return rates;
}

function suggestSizes(setDefaults) {
  const format = captureFormats.find(format => format.fourcc === $("capture-format").value);
  const sizes = format?.sizes.filter(mode => mode.kind === "discrete") || [];
  fillSuggestions("capture-widths", sizes.map(mode => mode.size[0]));
  fillSuggestions("capture-heights", sizes.map(mode => mode.size[1]));
  if (setDefaults) {
    const size = sizes.find(mode => mode.size[0] === 1920 && mode.size[1] === 1200) || sizes[0];
    $("capture-width").value = size?.size[0] ?? "";
    $("capture-height").value = size?.size[1] ?? "";
  }
  const rates = suggestRates();
  if (setDefaults) {
    const preferred = [60, 30, 50, 90, 120].find(rate => rates.includes(rate));
    $("capture-fps").value = preferred ?? rates[0] ?? 60;
  }
}

$("capture-format").addEventListener("change", () => suggestSizes(true));
$("capture-width").addEventListener("input", suggestRates);
$("capture-height").addEventListener("input", suggestRates);
captureForm.addEventListener("submit", async event => {
  event.preventDefault();
  const device = devices[Number($("devices").value)];
  const index = device?.device.match(/\/dev\/video(\d+)$/)?.[1];
  if (!index) return;
  const ticket = epoch;
  const button = captureForm.querySelector("button");
  button.disabled = true;
  $("capture-status").textContent = "Checking the advertised capture mode…";
  try {
    const response = await request(`/api/v1/cameras/${index}/capture-config`, {
      method: "POST",
      headers: {"Content-Type":"application/json"},
      body: JSON.stringify({
        encoding: $("capture-format").value === "MJPG" ? "mjpeg" : "yuyv",
        size: [$("capture-width").valueAsNumber, $("capture-height").valueAsNumber],
        fps: $("capture-fps").valueAsNumber,
      }),
    });
    const result = await response.json();
    if (ticket !== epoch) return;
    downloadConfig(result.config, "vision-capture-config.json");
    $("capture-status").textContent = result.calibration_changed
      ? "Downloaded preview configuration with UDP disabled. Use the new file at startup and calibrate this mode before enabling output."
      : "Downloaded configuration. Use the new file at startup.";
  } catch (error) {
    if (ticket === epoch) $("capture-status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

function controlField(control, writable) {
  const form = document.createElement("form");
  form.className = "controls camera-control";
  const label = document.createElement("label");
  label.textContent = control.name;
  const choices = control.choices;
  const input = document.createElement(choices.length ? "select" : "input");
  input.disabled = !writable;
  if (choices.length) {
    for (const choice of choices) input.add(new Option(choice.label, choice.value));
  } else {
    input.type = "text";
    input.inputMode = "numeric";
    input.placeholder = `${control.min} to ${control.max}`;
  }
  input.value = control.value ?? "";
  label.append(" ", input);
  form.append(label);
  if (writable) {
    const save = document.createElement("button");
    save.textContent = "Apply";
    form.append(save);
    if (control.exposure_presets.length) {
      const presets = document.createElement("select");
      presets.setAttribute("aria-label", "Exposure presets");
      presets.add(new Option("Exposure presets", ""));
      for (const preset of control.exposure_presets) presets.add(new Option(preset.label, preset.value));
      presets.addEventListener("change", () => {
        if (presets.value) input.value = presets.value;
      });
      form.append(presets);
    }
    form.addEventListener("submit", async event => {
      event.preventDefault();
      save.disabled = true;
      try {
        await request(`/api/v1/camera/controls/${control.id}`, {
          method: "POST", headers: {"Content-Type": "application/json"},
          body: JSON.stringify({value: input.value.trim()}),
        });
        await read();
        $("state").textContent = `${control.name} updated.`;
      } catch (error) { $("state").textContent = error.message; }
      finally { save.disabled = false; }
    });
  }
  return form;
}

async function read() {
  const device = devices[Number($("devices").value)];
  if (!device) return;
  const ticket = ++epoch;
  captureForm.hidden = true;
  $("capture-status").textContent = "";
  $("lock-color").disabled = true;
  canLockColor = false;
  const index = device.device.match(/\/dev\/video(\d+)$/)?.[1];
  if (!index) return;
  $("state").textContent = "Reading camera…";
  try {
    const response = await request(`/api/v1/cameras/${index}/capabilities`);
    const info = await response.json();
    if (ticket !== epoch) return;
    const selected = isActive(device);
    canLockColor = selected && info.can_lock_color;
    $("lock-color").disabled = !canLockColor || lockingColor;
    $("mode").textContent = info.mode;
    $("identity").textContent = [device.vendor_id && device.product_id && `USB ${device.vendor_id}:${device.product_id}`,
      device.serial, ...device.stable_paths].filter(Boolean).join(" · ");
    $("formats").replaceChildren(...info.formats.map(showFormat));
    captureFormats = info.formats.filter(format => ["MJPG", "YUYV"].includes(format.fourcc));
    $("capture-format").replaceChildren(...captureFormats.map(format => new Option(format.fourcc, format.fourcc)));
    if (captureFormats.length) {
      captureForm.hidden = false;
      const encoding = mode.capture.encoding === "mjpeg" ? "MJPG" : "YUYV";
      if (selected && captureFormats.some(format => format.fourcc === encoding)) {
        $("capture-format").value = encoding;
        [$("capture-width").value, $("capture-height").value] = mode.capture.size;
        $("capture-fps").value = mode.requested_fps;
        suggestSizes(false);
      } else {
        suggestSizes(true);
      }
    }
    $("edit-state").textContent = selected ? "Controls for the configured camera" : "Select this camera in Vision configuration to edit its controls.";
    $("controls").replaceChildren(...info.controls.map(control => controlField(control, selected && control.editable)));
    $("state").textContent = "";
  } catch (error) {
    if (ticket === epoch) $("state").textContent = error.message;
  }
}

async function refresh() {
  ++epoch;
  captureForm.hidden = true;
  $("read").disabled = true;
  $("flicker-read-exposure").disabled = true;
  $("lock-color").disabled = true;
  canLockColor = false;
  $("formats").replaceChildren();
  $("controls").replaceChildren();
  try {
    const [modeResponse, deviceResponse] = await Promise.all([request("/api/v1/mode"), request("/api/v1/cameras")]);
    mode = await modeResponse.json();
    devices = await deviceResponse.json();
    $("devices").replaceChildren(...devices.map((device, i) =>
      new Option(device.stable_paths[0] || device.device, String(i))));
    $("read").disabled = !devices.length;
    $("state").textContent = devices.length ? "" : "No V4L2 capture devices found.";
    const active = devices.findIndex(isActive);
    $("flicker-read-exposure").disabled = active === -1;
    if (active !== -1) {
      $("devices").value = String(active);
      await read();
    }
  } catch (error) { $("state").textContent = error.message; }
}

$("devices").addEventListener("change", () => {
  ++epoch;
  captureForm.hidden = true;
  $("capture-status").textContent = "";
  canLockColor = false;
  $("lock-color").disabled = true;
  $("controls").replaceChildren();
});
$("lock-color").addEventListener("click", async () => {
  lockingColor = true;
  measuredLock = null;
  $("download-color-lock").disabled = true;
  $("lock-color").disabled = true;
  $("lock-color-state").textContent = "Waiting for exposure and white balance to settle…";
  try {
    const response = await request("/api/v1/camera/lock-color", {method:"POST"});
    const result = await response.json();
    measuredLock = result.controls;
    $("download-color-lock").disabled = !measuredLock?.length;
    $("lock-color-state").textContent = `Locked at ${result.exposure_us} µs and ${result.temperature_kelvin} K.`;
  } catch (error) {
    $("lock-color-state").textContent = error.message;
  } finally {
    lockingColor = false;
    await read();
    $("lock-color").disabled = !canLockColor;
  }
});
$("download-color-lock").addEventListener("click", async () => {
  if (!measuredLock?.length) return;
  const controls = measuredLock;
  const button = $("download-color-lock");
  button.disabled = true;
  try {
    const config = await (await request("/api/v1/config")).json();
    const camera = config.active_camera_profile ? config.camera_profiles[config.active_camera_profile] : config.camera;
    if (camera?.backend !== "v4l2") throw new Error("The startup configuration does not use a V4L2 camera.");
    const fixed = new Set(controls.map(control => control.id));
    camera.controls = [...controls, ...(camera.controls || []).filter(control => !fixed.has(control.id))];
    const validated = await (await request("/api/v1/config/validate", {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify(config),
    })).json();
    downloadConfig(validated, "vision-camera-lock.json");
    $("lock-color-state").textContent = "Downloaded a configuration that restores the measured lock on startup and reconnect.";
  } catch (error) {
    $("lock-color-state").textContent = error.message;
  } finally {
    button.disabled = !measuredLock?.length;
  }
});
$("refresh").addEventListener("click", refresh);
$("read").addEventListener("click", read);
refresh();

$("flicker-read-exposure").addEventListener("click", async () => {
  const button = $("flicker-read-exposure");
  const device = devices.find(isActive);
  const index = device?.device.match(/\/dev\/video(\d+)$/)?.[1];
  if (!index) return;
  button.disabled = true;
  try {
    const response = await request(`/api/v1/cameras/${index}/capabilities`);
    const {exposure_us} = await response.json();
    if (exposure_us == null) throw new Error("The configured camera did not report an exposure duration.");
    $("flicker-exposure").value = exposure_us;
    $("flicker-state").textContent = `Current exposure is ${exposure_us} µs.`;
  } catch (error) {
    $("flicker-state").textContent = error.message;
  } finally {
    button.disabled = !devices.some(isActive);
  }
});

const flickerTrials = [];
$("flicker-start").addEventListener("click", async () => {
  const input = $("flicker-exposure");
  if (!input.reportValidity()) return;
  const exposure_us = input.value === "" ? null : Number(input.value);
  $("flicker-start").disabled = true;
  $("flicker-state").textContent = "Measuring luminance…";
  try {
    await request("/api/v1/camera/flicker", {
      method: "POST", headers: {"Content-Type":"application/json"}, body: JSON.stringify({exposure_us}),
    });
    const deadline = performance.now() + 6000;
    while (performance.now() < deadline) {
      await new Promise(resolve => setTimeout(resolve, 300));
      const response = await request("/api/v1/camera/flicker");
      if (response.status === 202) continue;
      const result = await response.json();
      flickerTrials.push(result);
      const row = document.createElement("li");
      const label = result.exposure_us ? `${result.exposure_us} µs` : "Unlabeled exposure";
      const frequency = result.apparent_frequency_hz === null ? "" : ` · ${result.apparent_frequency_hz.toFixed(2)} Hz apparent`;
      row.textContent = `${label} · ${(100 * result.worst_relative_rms).toFixed(2)}% worst-region RMS${frequency}`;
      $("flicker-results").append(row);
      const labeled = flickerTrials.filter(trial => trial.exposure_us);
      if (new Set(labeled.map(trial => trial.exposure_us)).size >= 2) {
        const best = labeled.reduce((a,b) => a.worst_relative_rms <= b.worst_relative_rms ? a : b);
        $("flicker-choice").textContent = `Lowest measured variation: ${best.exposure_us} µs. Apparent frequency may be aliased by the camera frame rate.`;
      }
      $("flicker-state").textContent = `Measured ${result.frames} frames at ${result.samples_per_second.toFixed(1)} FPS.`;
      return;
    }
    throw new Error("The measurement did not finish.");
  } catch (error) {
    $("flicker-state").textContent = error.message;
  } finally {
    $("flicker-start").disabled = false;
  }
});

const livePreview = $("preview");
const previewState = $("preview-state");
let previewRevision;
const previewEvents = new EventSource("/api/v1/events");

function clearPreview(message) {
  previewRevision = null;
  livePreview.hidden = true;
  livePreview.removeAttribute("src");
  previewState.textContent = message;
}

previewEvents.addEventListener("status", event => {
  const status = JSON.parse(event.data);
  if (!status.live || !status.preview_revision) {
    clearPreview("Waiting for the configured camera…");
  } else if (previewRevision !== status.preview_revision) {
    previewRevision = status.preview_revision;
    livePreview.src = `/api/v1/preview.bmp?frame=${previewRevision}`;
  }
});
livePreview.addEventListener("load", () => {
  if (previewRevision == null) return;
  livePreview.hidden = false;
  previewState.textContent = "Showing the configured capture source.";
});
livePreview.addEventListener("error", () => clearPreview("Camera preview unavailable."));
previewEvents.addEventListener("error", () => clearPreview("Reconnecting to Vision…"));
