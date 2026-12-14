const $ = id => document.getElementById(id);
const diagram = $("diagram");
const overlay = $("camera-overlay");
const ctx = diagram.getContext("2d");
const camera = overlay.getContext("2d");
const pad = 24;
const edges = {
  top: (u,v) => [u,v], right: (u,v) => [1-v,u],
  bottom: (u,v) => [1-u,1-v], left: (u,v) => [v,1-u],
};
let mode;
let zones = [];
let leds = [];
let identifyingLed;
let revision;
let image;
let pixels;
let pendingPreview = false;
let selectionVersion = 0;

function index() {
  return Math.max(0, Math.min(zones.length - 1, Math.round(Number($("led").value) || 0)));
}

function map(point) {
  return [pad + point[0] * (diagram.width - 2 * pad), pad + point[1] * (diagram.height - 2 * pad)];
}

function center(zone) {
  if (zone.area) return [zone.area.x + zone.area.width / 2, zone.area.y + zone.area.height / 2];
  return edges[zone.edge]((zone.start + zone.end) / 2, 0);
}

function draw() {
  ctx.clearRect(0, 0, diagram.width, diagram.height);
  ctx.strokeStyle = "#344559";
  ctx.strokeRect(pad, pad, diagram.width - 2 * pad, diagram.height - 2 * pad);
  zones.forEach((zone, i) => {
    const [x, y] = map(center(zone));
    const rgb = leds[i];
    ctx.fillStyle = (zone.enabled || i === identifyingLed) && rgb
      ? `rgb(${rgb.map(v => Math.round(255 * (v / 255) ** (1 / 2.2))).join(",")})`
      : "#344559";
    ctx.beginPath();
    ctx.arc(x, y, i === index() ? 6 : 3, 0, Math.PI * 2);
    ctx.fill();
  });
  const zone = zones[index()];
  if (!zone) return;
  const [x, y] = map(center(zone));
  ctx.strokeStyle = "#9ceac9";
  ctx.beginPath();
  ctx.arc(x, y, 8, 0, Math.PI * 2);
  ctx.stroke();
  ctx.fillStyle = "#eef4fc";
  ctx.font = "14px system-ui";
  ctx.fillText(`LED ${index()}`, Math.min(x + 12, diagram.width - 70), Math.max(15, y - 8));
  const area = zone.area;
  const near = $("sampling-near").valueAsNumber;
  const far = $("sampling-far").valueAsNumber;
  if (!area && (!Number.isFinite(near) || !Number.isFinite(far) || near >= far)) return;
  const corners = area
    ? [[area.x, area.y], [area.x + area.width, area.y], [area.x + area.width, area.y + area.height], [area.x, area.y + area.height]]
    : [[zone.start,near],[zone.end,near],[zone.end,far],[zone.start,far]].map(p => edges[zone.edge](...p));
  ctx.beginPath();
  for (const point of corners) ctx.lineTo(...map(point));
  ctx.closePath();
  ctx.stroke();
}

function drawOverlay() {
  camera.clearRect(0, 0, overlay.width, overlay.height);
  if (image) camera.drawImage(image, 0, 0, overlay.width, overlay.height);
  if (!pixels || !image) return;
  const [w, h] = pixels.image_size;
  camera.fillStyle = "#ffb44e";
  for (const [x, y] of pixels.camera_pixels) {
    camera.beginPath();
    camera.arc((x + 0.5) * overlay.width / w, (y + 0.5) * overlay.height / h, 2, 0, Math.PI * 2);
    camera.fill();
  }
}

async function samples() {
  const ticket = ++selectionVersion;
  const offset = index();
  try {
    const response = await fetch(`/api/v1/layout/${offset}/pixels`);
    if (!response.ok) throw new Error("Sampling map unavailable.");
    const data = await response.json();
    if (ticket !== selectionVersion) return;
    pixels = data;
    $("coverage").textContent = !data.enabled ? "This LED is disabled in the running layout."
      : `LED ${offset} · ${new Set(data.camera_pixels.map(point => point.join())).size} distinct pixels · ${data.missing} missing samples`;
    drawOverlay();
  } catch (error) {
    if (ticket === selectionVersion) $("coverage").textContent = error.message;
  }
}

function placement() {
  const custom = $("placement").value === "area";
  $("edge").hidden = custom;
  $("area").hidden = !custom;
}

function showSelection() {
  const zone = zones[index()];
  if (!zone) return;
  $("led").value = index();
  $("led").max = zones.length - 1;
  $("move-index").max = zones.length - 1;
  $("move-index").value = index();
  $("enabled").checked = zone.enabled;
  $("placement").value = zone.area ? "area" : "edge";
  $("side").value = zone.edge;
  $("start").value = zone.start;
  $("end").value = zone.end;
  const [cx, cy] = center(zone);
  const area = zone.area || {x: Math.max(0, Math.min(.97, cx - .015)), y: Math.max(0, Math.min(.97, cy - .015)), width: .03, height: .03};
  for (const key of ["x", "y", "width", "height"]) $(key).value = area[key];
  placement();
  draw();
  samples();
}

$("led").addEventListener("change", showSelection);
$("placement").addEventListener("change", placement);
diagram.addEventListener("click", event => {
  if (!zones.length) return;
  const rect = diagram.getBoundingClientRect();
  const x = (event.clientX - rect.left) * diagram.width / rect.width;
  const y = (event.clientY - rect.top) * diagram.height / rect.height;
  let nearest = index();
  let distance = Infinity;
  zones.forEach((zone, i) => {
    const [px, py] = map(center(zone));
    const squared = (x - px) ** 2 + (y - py) ** 2;
    if (squared < distance) { distance = squared; nearest = i; }
  });
  $("led").value = nearest;
  showSelection();
});

$("zone").addEventListener("submit", event => {
  event.preventDefault();
  if (!zones.length) return;
  const selected = index();
  const zone = {edge:$("side").value, start:Number($("start").value), end:Number($("end").value), enabled:$("enabled").checked};
  if ($("placement").value === "area") {
    const area = Object.fromEntries(["x","y","width","height"].map(key => [key, Number($(key).value)]));
    if (!(area.width > 0 && area.height > 0 && area.x >= 0 && area.y >= 0 && area.x + area.width <= 1 && area.y + area.height <= 1)) {
      $("status").textContent = "Keep the custom area inside the normalized screen.";
      return;
    }
    zone.area = area;
  } else if (!(zone.start >= 0 && zone.end <= 1 && zone.start < zone.end)) {
    $("status").textContent = "Choose a start and end between 0 and 1, with the end after the start.";
    return;
  }
  zones[selected] = zone;
  draw();
  $("status").textContent = `LED ${selected} saved to the layout draft.`;
});

$("add").addEventListener("click", () => {
  if (!zones.length || zones.length >= 1000) return;
  const selected = index();
  zones.splice(selected + 1, 0, structuredClone(zones[selected]));
  $("led").value = selected + 1;
  showSelection();
  $("status").textContent = `Draft contains ${zones.length} LEDs. Match the count to the physical controller before enabling output.`;
});
$("remove").addEventListener("click", () => {
  if (zones.length < 2) return;
  zones.splice(index(), 1);
  showSelection();
  $("status").textContent = `Draft contains ${zones.length} LEDs. Match the count to the physical controller before enabling output.`;
});
$("move-led").addEventListener("click", () => {
  const destination = $("move-index");
  if (!zones.length || !destination.reportValidity()) return;
  const previous = index();
  const target = destination.valueAsNumber;
  if (target === previous) return;
  const [zone] = zones.splice(previous, 1);
  zones.splice(target, 0, zone);
  $("led").value = target;
  showSelection();
  $("status").textContent = `Moved LED ${previous} to index ${target} in the layout draft.`;
});
$("reset").addEventListener("click", () => {
  if (!mode) return;
  zones = structuredClone(mode.led_layout);
  resetSampling();
  showSelection();
  $("status").textContent = "Draft reset to the configured layout.";
});
$("download").addEventListener("click", () => {
  if (!zones.length) return;
  const url = URL.createObjectURL(new Blob([JSON.stringify({led_layout:zones}, null, 2) + "\n"], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "vision-led-layout.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
});

function resetSampling() {
  $("sampling-method").value = mode.sampling_method;
  [$("sampling-near").value, $("sampling-far").value] = mode.sampling_depths;
  [$("sampling-along").value, $("sampling-across").value] = mode.sampling_density;
}
$("sampling-near").addEventListener("input", draw);
$("sampling-far").addEventListener("input", draw);

$("download-named").addEventListener("click", async () => {
  const name = $("layout-name").value.trim();
  const status = $("status");
  if (!name || !zones.length) {
    status.textContent = "Enter a layout name.";
    return;
  }
  const inputs = ["sampling-near", "sampling-far", "sampling-along", "sampling-across"];
  if (!inputs.every(id => $(id).reportValidity())) return;
  const [near, far, along, across] = inputs.map(id => $(id).valueAsNumber);
  const method = $("sampling-method").value;
  const draft = structuredClone(zones);
  const button = $("download-named");
  button.disabled = true;
  try {
    const backup = await fetch("/api/v1/config");
    if (!backup.ok) throw new Error("Could not load startup configuration.");
    const config = await backup.json();
    config.led_layouts = {...config.led_layouts, [name]: {
      zones: draft,
      sampling_depths: [near, far],
      sampling_density: [along, across],
      sampling_method: method,
    }};
    config.active_led_layout = name;
    config.output_enabled = false;
    const response = await fetch("/api/v1/config/validate", {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify(config),
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || "Layout configuration is invalid.");
    const url = URL.createObjectURL(new Blob([JSON.stringify(result, null, 2) + "\n"], {type:"application/json"}));
    const link = document.createElement("a");
    link.href = url;
    link.download = "vision-config-with-layout.json";
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 5000);
    status.textContent = "Downloaded configuration with the named layout selected and UDP disabled.";
  } catch (error) {
    status.textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

fetch("/api/v1/mode").then(response => {
  if (!response.ok) throw new Error("Could not load the configured layout.");
  return response.json();
}).then(data => {
  mode = data;
  resetSampling();
  $("sampling-settings").disabled = false;
  $("identify-index").max = data.led_layout.length - 1;
  $("identify-status").textContent = data.output_enabled ? "" : "UDP output is disabled. Identification appears in the diagram.";
  zones = structuredClone(data.led_layout);
  $("led").max = zones.length - 1;
  showSelection();
}).catch(error => { $("status").textContent = error.message; });

$("identify").addEventListener("click", async () => {
  const input = $("identify-index");
  if (!input.value || !input.reportValidity()) return;
  try {
    const response = await fetch(`/api/v1/layout/${input.valueAsNumber}/identify`, {method:"POST"});
    if (!response.ok) throw new Error("Identification requires live capture and an idle calibration session.");
  } catch (error) { $("identify-status").textContent = error.message; }
});
$("identify-stop").addEventListener("click", async () => {
  try {
    const response = await fetch("/api/v1/layout/identify", {method:"DELETE"});
    if (!response.ok) throw new Error("Could not stop identification.");
  } catch (error) { $("identify-status").textContent = error.message; }
});

new EventSource("/api/v1/events").addEventListener("status", async event => {
  const status = JSON.parse(event.data);
  leds = status.leds;
  identifyingLed = status.identifying_led;
  $("identify").disabled = !mode || !status.live;
  $("identify-stop").disabled = status.identifying_led == null;
  if (status.identifying_led != null) {
    $("identify-status").textContent = `Identifying active strip index ${status.identifying_led}.`;
    $("identify-status").dataset.active = "true";
  } else if ($("identify-status").dataset.active) {
    $("identify-status").textContent = "Identification ended.";
    delete $("identify-status").dataset.active;
  }
  draw();
  if (!status.live) {
    image?.close();
    image = null;
    revision = null;
    drawOverlay();
    return;
  }
  if (pendingPreview || !status.preview_revision || status.preview_revision === revision) return;
  pendingPreview = true;
  try {
    const response = await fetch("/api/v1/preview.bmp");
    if (!response.ok) return;
    const next = await createImageBitmap(await response.blob());
    image?.close();
    image = next;
    revision = status.preview_revision;
    overlay.width = next.width;
    overlay.height = next.height;
    await samples();
  } catch {
    $("coverage").textContent = "Camera preview unavailable.";
  } finally { pendingPreview = false; }
});
