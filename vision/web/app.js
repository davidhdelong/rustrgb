const $ = id => document.getElementById(id);
const strip = $("strip");
const ctx = strip.getContext("2d");
let mode;
let prior;
let previewRevision;
let points = [];

function layout({led_layout, counts, start_index, clockwise}) {
  const sides = [
    t => [t, 0], t => [1, t], t => [1 - t, 1], t => [0, 1 - t],
  ];
  if (led_layout) {
    const side = {top:0, right:1, bottom:2, left:3};
    return led_layout.map(zone => zone.area
      ? [zone.area.x + zone.area.width / 2, zone.area.y + zone.area.height / 2]
      : sides[side[zone.edge]]((zone.start + zone.end) / 2));
  }
  const all = counts.flatMap((count, edge) =>
    Array.from({length: count}, (_, i) => sides[edge]((i + 0.5) / count)));
  const rotated = [...all.slice(start_index), ...all.slice(0, start_index)];
  return clockwise ? rotated : [rotated[0], ...rotated.slice(1).reverse()];
}

function draw(leds) {
  const pad = 20;
  ctx.clearRect(0, 0, strip.width, strip.height);
  ctx.strokeStyle = "#2c3a4b";
  ctx.strokeRect(pad, pad, strip.width - 2 * pad, strip.height - 2 * pad);
  points.forEach(([x, y], i) => {
    const color = leds[i];
    ctx.fillStyle = color
      ? `rgb(${color.map(c => Math.round(255 * (c / 255) ** (1 / 2.2))).join(",")})`
      : "#344559";
    ctx.beginPath();
    ctx.arc(pad + x * (strip.width - 2 * pad), pad + y * (strip.height - 2 * pad), 3.4, 0, Math.PI * 2);
    ctx.fill();
  });
}

function showMode(profile) {
  if (!mode) return;
  const calibration = profile ? ` · ${profile}` : (mode.calibrated ? "" : " · Calibration required");
  const warnings = mode.calibration_warnings?.length ? " · Calibration startup warning in Diagnostics" : "";
  $("mode").textContent = `${mode.backend} · ${mode.width} × ${mode.height} · ${mode.requested_fps} FPS requested${calibration}${warnings}`;
}

fetch("/api/v1/mode").then(res => {
  if (!res.ok) throw new Error("Mode request failed");
  return res.json();
}).then(data => {
  mode = data;
  points = layout(data);
  showMode(data.profile_name);
  $("destination").textContent = data.output_enabled ? `UDP output · ${data.destination}` : "UDP output disabled";
  draw([]);
}).catch(() => { $("mode").textContent = "Camera mode unavailable"; });

const connection = new EventSource("/api/v1/events");
connection.addEventListener("status", event => {
  const status = JSON.parse(event.data);
  const time = performance.now();
  if (prior && time - prior.time >= 800) {
    const elapsed = (time - prior.time) / 1000;
    $("fps").textContent = status.live ? ((status.captured - prior.captured) / elapsed).toFixed(1) : "—";
    $("processing-rate").textContent = status.live ? ((status.frames - prior.frames) / elapsed).toFixed(1) : "—";
    $("out-rate").textContent = ((status.sent - prior.sent) / elapsed).toFixed(1);
    prior = null;
  }
  prior ??= {time, captured: status.captured, frames: status.frames, sent: status.sent};
  const fallback = status.camera_fallback?.mode;
  $("state").textContent = fallback
    ? (fallback === "fade" ? "Camera offline · fading LED output" : "Camera offline · holding the last colors")
    : status.last_error || (status.live ? "Camera live" : "Waiting for camera");
  $("latency").textContent = status.live ? `${(status.processing_us / 1000).toFixed(2)} ms` : "—";
  for (const [id, value] of [["skipped", status.skipped], ["reconnects", status.reconnects], ["network-errors", status.network_errors]]) {
    $(id).textContent = value;
  }
  const image = $("preview");
  image.hidden = !status.live || !status.preview_revision;
  if (!image.hidden && status.preview_revision !== previewRevision) {
    previewRevision = status.preview_revision;
    image.src = `/api/v1/preview.bmp?frame=${previewRevision}`;
  }
  if (!status.live) previewRevision = null;
  if (mode) {
    showMode(status.profile_name);
    draw(status.leds);
  }
  const { horizontal, vertical } = status.crop;
  const crop = horizontal || vertical
    ? ` · crop ${Math.round(horizontal * 100)}% horizontal, ${Math.round(vertical * 100)}% vertical per edge`
    : "";
  $("coverage").textContent = status.live
    ? `${status.leds.filter(color => color !== null).length} of ${status.leds.length} zones sampled${crop}`
    : "";
});
connection.onerror = () => {
  prior = null;
  previewRevision = null;
  $("state").textContent = "Reconnecting to Vision…";
  $("preview").hidden = true;
  draw([]);
};

async function refreshResources() {
  if (document.hidden) return;
  try {
    const response = await fetch("/api/v1/resources", {signal: AbortSignal.timeout(2000)});
    if (!response.ok) return;
    const metrics = await response.json();
    $("cpu").textContent = metrics.cpu_percent === null ? "—" : `${metrics.cpu_percent.toFixed(1)}%`;
    $("rss").textContent = metrics.resident_bytes === null ? "—" : `${(metrics.resident_bytes / 1048576).toFixed(1)} MiB`;
  } catch {
    $("cpu").textContent = "—";
    $("rss").textContent = "—";
  }
}
refreshResources();
setInterval(refreshResources, 2500);
