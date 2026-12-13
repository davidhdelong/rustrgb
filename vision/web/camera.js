const $ = id => document.getElementById(id);
let devices = [];
let mode;
let epoch = 0;
let canLockColor = false;
let lockingColor = false;
const activePath = () => mode?.capture?.device;

async function request(path, options) {
  const response = await fetch(path, options);
  if (!response.ok) {
    const error = await response.json().catch(() => ({}));
    throw new Error(error.error || `Camera request failed (${response.status})`);
  }
  return response;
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
  $("lock-color").disabled = true;
  canLockColor = false;
  const index = device.device.match(/\/dev\/video(\d+)$/)?.[1];
  if (!index) return;
  $("state").textContent = "Reading camera…";
  try {
    const response = await request(`/api/v1/cameras/${index}/capabilities`);
    const info = await response.json();
    if (ticket !== epoch) return;
    const selected = activePath() === device.device || device.stable_paths.includes(activePath());
    canLockColor = selected && info.can_lock_color;
    $("lock-color").disabled = !canLockColor || lockingColor;
    $("mode").textContent = info.mode;
    $("identity").textContent = [device.vendor_id && device.product_id && `USB ${device.vendor_id}:${device.product_id}`,
      device.serial, ...device.stable_paths].filter(Boolean).join(" · ");
    $("formats").replaceChildren(...info.formats.map(showFormat));
    $("edit-state").textContent = selected ? "Controls for the configured camera" : "Select this camera in Vision configuration to edit its controls.";
    $("controls").replaceChildren(...info.controls.map(control => controlField(control, selected && control.editable)));
    $("state").textContent = "";
  } catch (error) {
    if (ticket === epoch) $("state").textContent = error.message;
  }
}

async function refresh() {
  ++epoch;
  $("read").disabled = true;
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
    const active = devices.findIndex(device => activePath() === device.device || device.stable_paths.includes(activePath()));
    if (active !== -1) {
      $("devices").value = String(active);
      await read();
    }
  } catch (error) { $("state").textContent = error.message; }
}

$("devices").addEventListener("change", () => {
  ++epoch;
  canLockColor = false;
  $("lock-color").disabled = true;
  $("controls").replaceChildren();
});
$("lock-color").addEventListener("click", async () => {
  lockingColor = true;
  $("lock-color").disabled = true;
  $("lock-color-state").textContent = "Waiting for exposure and white balance to settle…";
  try {
    const response = await request("/api/v1/camera/lock-color", {method:"POST"});
    const result = await response.json();
    $("lock-color-state").textContent = `Locked at ${result.exposure_us} µs and ${result.temperature_kelvin} K.`;
  } catch (error) {
    $("lock-color-state").textContent = error.message;
  } finally {
    lockingColor = false;
    await read();
    $("lock-color").disabled = !canLockColor;
  }
});
$("refresh").addEventListener("click", refresh);
$("read").addEventListener("click", read);
refresh();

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
