const $ = id => document.getElementById(id);
const frame = $("frame");
const ctx = frame.getContext("2d");
let grid;
let points;
let capture;
let image;
let validated;

function invalidate() {
  validated = null;
  $("export").disabled = true;
  $("store").disabled = true;
  $("measure-color").disabled = true;
  $("gray-sweep").disabled = true;
}

function resetGrid() {
  grid = $("grid").value.split("x").map(Number);
  points = Array(grid[0] * grid[1]).fill(null);
  $("point").max = points.length;
  $("point").value = 1;
  invalidate();
  render();
}

function selection() {
  return Math.max(0, Math.min(points.length - 1, Math.round(Number($("point").value) || 1) - 1));
}

function render() {
  ctx.clearRect(0, 0, frame.width, frame.height);
  if (!image || !capture) return;
  ctx.drawImage(image, 0, 0, frame.width, frame.height);
  const sx = frame.width / capture.size[0];
  const sy = frame.height / capture.size[1];
  const line = (a, b) => {
    if (!a || !b) return;
    ctx.beginPath();
    ctx.moveTo(a.x * sx, a.y * sy);
    ctx.lineTo(b.x * sx, b.y * sy);
    ctx.stroke();
  };
  ctx.strokeStyle = "#75e8bc";
  for (let i = 0; i < points.length; i++) {
    if (i % grid[0] !== grid[0] - 1) line(points[i], points[i + 1]);
    line(points[i], points[i + grid[0]]);
  }
  points.forEach((point, i) => {
    if (!point) return;
    ctx.fillStyle = i === selection() ? "#fff0a3" : "#75e8bc";
    ctx.beginPath();
    ctx.arc(point.x * sx, point.y * sy, i === selection() ? 5 : 2.5, 0, 2 * Math.PI);
    ctx.fill();
  });
}

async function request(path, options) {
  const key = $("calibration-key").value.trim();
  const headers = new Headers(options?.headers);
  if (key && path.startsWith("/api/v1/calibration/")) headers.set("Authorization", `Bearer ${key}`);
  const response = await fetch(path, {...options, headers});
  if (!response.ok) {
    const data = await response.json().catch(() => ({}));
    throw new Error(data.error || `Request failed (${response.status})`);
  }
  return response;
}

function say(message) { $("status").textContent = message; }
function draft() {
  return {version: 1, name: $("name").value.trim(), capture, grid, observations: points};
}

$("grid").addEventListener("change", resetGrid);
$("name").addEventListener("input", invalidate);
$("point").addEventListener("input", render);
$("freeze").addEventListener("click", async () => {
  if (!capture) return;
  try {
    const response = await request("/api/v1/preview.bmp");
    const next = await createImageBitmap(await response.blob());
    image?.close();
    image = next;
    frame.width = image.width;
    frame.height = image.height;
    render();
    say("Frame frozen.");
  } catch (error) { say(error.message); }
});

frame.addEventListener("click", event => {
  if (scanning || !capture || !image) return;
  const bounds = frame.getBoundingClientRect();
  const pixel = (delta, extent, size) => Math.max(0, Math.min(size - 1, delta * size / extent));
  const index = selection();
  points[index] = {
    x: pixel(event.clientX - bounds.left, bounds.width, capture.size[0]),
    y: pixel(event.clientY - bounds.top, bounds.height, capture.size[1]),
  };
  invalidate();
  say(`Point ${index + 1} recorded.`);
  if (index + 1 < points.length) $("point").value = index + 2;
  render();
});

$("clear").addEventListener("click", () => {
  points[selection()] = null;
  invalidate();
  render();
});

$("review").addEventListener("click", async () => {
  if (!capture) return;
  const body = JSON.stringify(draft());
  invalidate();
  try {
    const response = await request("/api/v1/calibration/validate", {
      method: "POST", headers: {"Content-Type": "application/json"}, body,
    });
    const {coverage} = await response.json();
    if (body !== JSON.stringify(draft())) return;
    validated = body;
    $("export").disabled = false;
    $("store").disabled = false;
    $("measure-color").disabled = false;
    $("gray-sweep").disabled = false;
    say(`${coverage.valid_triangles} of ${coverage.total_triangles} triangles usable. ${coverage.missing_points} points missing. ${coverage.compressed_triangles} triangles too compressed.`);
  } catch (error) { say(error.message); }
});

$("export").addEventListener("click", () => {
  if (!validated) return;
  const url = URL.createObjectURL(new Blob([validated + "\n"], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "vision-calibration.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
});

$("import").addEventListener("change", async () => {
  if (!capture) return;
  try {
    const file = $("import").files?.[0];
    if (!file || file.size > 524288) throw new Error("Choose a calibration JSON file under 512 KiB.");
    const profile = JSON.parse(await file.text());
    await request("/api/v1/calibration/validate", {
      method: "POST", headers: {"Content-Type": "application/json"}, body: JSON.stringify(profile),
    });
    populate(profile);
    say("Profile imported for editing.");
  } catch (error) { say(error.message); }
});

function populate(profile) {
  const value = profile.grid.join("x");
  if (![...$("grid").options].some(option => option.value === value)) {
    $("grid").add(new Option(`${profile.grid[0]} × ${profile.grid[1]}`, value));
  }
  $("grid").value = value;
  resetGrid();
  points = profile.observations;
  $("name").value = profile.name;
  render();
}

const profilePath = "/api/v1/calibration/profiles";
async function refreshProfiles(selected) {
  const entries = await (await request(profilePath)).json();
  $("saved").replaceChildren(new Option("Choose a profile", ""));
  for (const entry of entries) {
    const sameCamera = ["backend", "device", "encoding"].every(key => entry.capture[key] === capture[key])
      && entry.capture.size.join() === capture.size.join();
    if (sameCamera) $("saved").add(new Option(entry.name, entry.id));
  }
  if (selected) $("saved").value = selected;
  profileSelection();
}
function profileSelection() {
  $("load").disabled = !$("saved").value;
  $("activate").disabled = !$("saved").value;
}

$("saved").addEventListener("change", profileSelection);
$("store").addEventListener("click", async () => {
  if (!validated || scanning) return;
  try {
    const {id} = await (await request(profilePath, {
      method: "POST", headers: {"Content-Type":"application/json"}, body: validated,
    })).json();
    await refreshProfiles(id);
    say("Profile saved. Select Activate saved profile to apply it.");
  } catch (error) { say(error.message); }
});
$("load").addEventListener("click", async () => {
  if (scanning || !$("saved").value) return;
  try {
    const response = await request(`${profilePath}/${$("saved").value}`);
    populate(await response.json());
    say("Saved profile loaded for editing.");
  } catch (error) { say(error.message); }
});
$("activate").addEventListener("click", async () => {
  if (scanning || !$("saved").value) return;
  try {
    const response = await request(`${profilePath}/${$("saved").value}/activate`, {
      method: "POST", headers: {"Content-Type":"application/json"}, body: "null",
    });
    const {name} = await response.json();
    say(`Profile selected: ${name}. The lighting worker applies it on the next captured frame.`);
  } catch (error) { say(error.message); }
});

resetGrid();
request("/api/v1/mode").then(res => res.json()).then(mode => {
  capture = mode.capture;
  $("mode").textContent = `${mode.backend} · ${capture.size.join(" × ")} · ${capture.encoding}`;
  if (mode.profile_storage) {
    $("storage").hidden = false;
    return refreshProfiles();
  }
}).catch(error => say(error.message));

let pairWatch;
$("pair-display").addEventListener("click", async () => {
  clearInterval(pairWatch);
  try {
    const response = await request("/api/v1/calibration/display/pair", {method:"POST"});
    const {code, expires_seconds} = await response.json();
    const expires = Date.now() + expires_seconds * 1000;
    $("pair-status").textContent = `Enter ${code} on the television within ${expires_seconds} seconds.`;
    pairWatch = setInterval(async () => {
      if (Date.now() >= expires) {
        clearInterval(pairWatch);
        $("pair-status").textContent = "Pairing code expired.";
        return;
      }
      try {
        const check = await request("/api/v1/calibration/display/status");
        if ((await check.json()).paired) {
          clearInterval(pairWatch);
          $("pair-status").textContent = "Display paired.";
        }
      } catch (error) {
        clearInterval(pairWatch);
        $("pair-status").textContent = error.message;
      }
    }, 500);
  } catch (error) {
    $("pair-status").textContent = error.message;
  }
});

const patternPath = "/api/v1/calibration/pattern";
let scanning = false;
let canceled = false;
let gridPhase;
let scanPoll = false;
let scanCommandPending = false;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

async function configureMeasurement() {
  const settling = $("settling-ms");
  const frames = $("measurement-frames");
  if (!settling.reportValidity() || !frames.reportValidity()) throw new Error("Check measurement settings.");
  const response = await request("/api/v1/calibration/display/status");
  if (!(await response.json()).paired) throw new Error("Pair the television display first.");
  await request("/api/v1/calibration/display/measurement", {
    method:"POST",
    headers:{"Content-Type":"application/json"},
    body:JSON.stringify({settling_ms:settling.valueAsNumber, frames:frames.valueAsNumber}),
  });
}

async function reportDisplayGeometry() {
  const response = await request("/api/v1/calibration/display/status");
  const {dimensions} = await response.json();
  if (!dimensions) return "";
  const [width, height] = dimensions;
  const expected = 16 / 9;
  const warning = Math.abs(width / height / expected - 1) > .03
    ? " Aspect ratio differs from the target TV’s 16:9 format." : "";
  return `Rendered at ${width} × ${height} browser pixels.${warning}`;
}

$("show-diagnostic").addEventListener("click", async () => {
  const output = $("display-diagnostics");
  if (scanning) return;
  const kind = $("diagnostic-pattern").value;
  let target = {kind};
  if (kind.startsWith("gray_")) {
    const bit = $("gray-bit");
    if (!bit.reportValidity()) return;
    target = {kind:"gray_code", vertical:kind === "gray_x", bit:bit.valueAsNumber,
      inverse:$("gray-inverse").checked};
  }
  if (!await configureMeasurement().then(() => true, error => {
    output.textContent = error.message;
    return false;
  })) return;
  try {
    const {id} = await observe(target, () => false);
    const geometry = await reportDisplayGeometry();
    if (!validated) {
      output.textContent = `${geometry} Validate a geometry profile to compare this pattern with the camera image.`;
      return;
    }
    const response = await request(`${patternPath}/${id}/validate`, {
      method:"POST", headers:{"Content-Type":"application/json"}, body:validated,
    });
    const result = await response.json();
    const edgeNames = ["Top", "Right", "Bottom", "Left"];
    const messages = {
      outer_clipped: "outer border missing, possible overscan",
      local_obstruction: "part of a border is missing, check for an overlay or obstruction",
      weak_signal: "both borders are faint or missing",
      insufficient_coverage: "camera geometry has gaps along this edge",
    };
    const issues = result.boundary?.flatMap((edge, index) => messages[edge.status]
      ? [`${edgeNames[index]}: ${messages[edge.status]}.`] : []);
    const edges = issues?.length ? ` ${issues.join(" ")}` : "";
    output.textContent = `${geometry} ${result.matched ? "Camera pattern matched." : "Camera pattern differed."}${edges}`;
  } catch (error) { output.textContent = error.message; }
});
$("clear-diagnostic").addEventListener("click", async () => {
  if (scanning) return;
  try {
    await request(patternPath, {method:"DELETE"});
    $("display-diagnostics").textContent = "";
  } catch (error) { $("display-diagnostics").textContent = error.message; }
});

async function observe(target, abort = () => canceled) {
  const command = await (await request(patternPath, {
    method: "POST",
    headers: {"Content-Type":"application/json"},
    body: JSON.stringify(target),
  })).json();
  const deadline = performance.now() + 10000;
  while (!abort() && performance.now() < deadline) {
    await sleep(150);
    if (abort()) break;
    const response = await request(`${patternPath}/${command.id}/result`);
    if (response.status === 200) return {id:command.id, observation:(await response.json()).observation};
  }
  throw new Error(abort() ? "Scan stopped." : "No fresh camera frame. Check that the TV display is paired and fullscreen.");
}

const scanPath = "/api/v1/calibration/scan";
const gridActions = ["grid", "point", "clear", "import", "freeze", "review", "show-diagnostic", "measure-color"];

function showScan(status) {
  if (status.phase === "idle") {
    say("No scan has started.");
    return;
  }
  const wasActive = gridPhase === "running" || gridPhase === "paused";
  gridPhase = status.phase;
  const active = gridPhase === "running" || gridPhase === "paused";
  const gray = status.gray_code;
  if (!gray) {
    if (!wasActive) invalidate();
    grid = status.grid;
    points = status.observations;
    $("grid").value = grid.join("x");
    $("point").max = points.length;
    $("point").value = Math.min(points.length, status.completed + 1);
    render();
  }
  scanning = active;
  $("gray-sweep").disabled = active || !validated;
  for (const id of gridActions) $(id).disabled = active;
  $("measure-color").disabled = active || !validated;
  $("auto").disabled = active;
  $("pause-auto").disabled = !active;
  $("pause-auto").textContent = gridPhase === "paused" ? "Resume scan" : "Pause scan";
  $("cancel-auto").disabled = !active;
  $("restart-auto").disabled = false;
  if (active) {
    const unit = gray ? "Gray-code patterns" : "points";
    say(`${gridPhase === "paused" ? "Scan paused." : "Scanning."} ${status.completed} of ${status.total} ${unit} measured.`);
  } else if (gridPhase === "complete" && gray) {
    const weak = gray.filter(result => !result.validation.matched);
    const details = weak.map(({target}) =>
      `${target.vertical ? "X" : "Y"} bit ${target.bit}${target.inverse ? " inverted" : ""}`);
    say(`Gray-code sweep finished. ${gray.length - weak.length} of ${gray.length} patterns matched the camera image.`);
    $("display-diagnostics").textContent = details.length ? `Weak or unmatched: ${details.join(", ")}.` : "";
  } else if (gridPhase === "complete") {
    const missed = points.filter(point => !point).length;
    const outer = points.filter((point, index) => {
      const x = index % grid[0], y = Math.floor(index / grid[0]);
      return !point && (x === 0 || y === 0 || x === grid[0] - 1 || y === grid[1] - 1);
    }).length;
    say(`Scan finished. ${missed} points need manual verification.${outer ? ` ${outer} edge points are missing.` : ""}`);
    reportDisplayGeometry().then(geometry => { $("display-diagnostics").textContent = geometry; }).catch(() => {});
  } else {
    say(status.error || "Scan canceled.");
  }
}

async function followScan() {
  if (scanPoll) return;
  scanPoll = true;
  try {
    do {
      showScan(await (await request(scanPath)).json());
      if (gridPhase !== "running" && gridPhase !== "paused") break;
      await sleep(350);
    } while (true);
  } catch (error) {
    scanning = false;
    $("auto").disabled = false;
    for (const id of gridActions) $(id).disabled = false;
    $("measure-color").disabled = !validated;
    say(error.message);
  } finally {
    scanPoll = false;
  }
}

async function controlScan(action, profile = null) {
  if (scanCommandPending) return;
  scanCommandPending = true;
  try {
    if (action === "start") await configureMeasurement();
    const response = await request(scanPath, {
      method:"POST", headers:{"Content-Type":"application/json"},
      body:JSON.stringify(action === "start" ? {action, ...(profile ? {profile} : {grid})} : {action}),
    });
    showScan(await response.json());
    if (gridPhase === "running" || gridPhase === "paused") followScan();
  } catch (error) {
    say(error.message);
  } finally {
    scanCommandPending = false;
  }
}

$("auto").addEventListener("click", () => { if (!scanning && capture) controlScan("start"); });
$("gray-sweep").addEventListener("click", () => {
  if (!scanning && validated) controlScan("start", JSON.parse(validated));
});
$("attach-scan").addEventListener("click", () => { if (capture) followScan(); });
$("pause-auto").addEventListener("click", () => controlScan(gridPhase === "paused" ? "resume" : "pause"));
$("restart-auto").addEventListener("click", () => controlScan("restart"));
$("cancel-auto").addEventListener("click", () => {
  if (gridPhase === "running" || gridPhase === "paused") {
    controlScan("cancel");
  } else {
    canceled = true;
    say("Calibration canceled.");
  }
});

let regional;
const patchPath = "/api/v1/calibration/regional/patch";
const linearize = value => {
  const encoded = value / 255;
  return encoded <= .04045 ? encoded / 12.92 : ((encoded + .055) / 1.055) ** 2.4;
};

async function capturePatch(rgb, profile) {
  const command = await (await request(patchPath, {
    method: "POST",
    headers: {"Content-Type": "application/json"},
    body: JSON.stringify({rgb, profile}),
  })).json();
  const deadline = performance.now() + 10000;
  while (!canceled && performance.now() < deadline) {
    await sleep(150);
    if (canceled) break;
    const response = await request(`${patchPath}/${command.id}`);
    if (response.status === 200) return response.json();
  }
  throw new Error(canceled ? "Color measurement stopped." : "No settled camera frame. Check that the TV display is paired and fullscreen.");
}

function drawRegions(result) {
  const map = $("regional-map");
  map.hidden = false;
  const ctx = map.getContext("2d");
  const [columns, rows] = result.size;
  const w = map.width / columns;
  const h = map.height / rows;
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.font = "16px system-ui";
  result.regions.forEach((region, i) => {
    const x = (i % columns) * w;
    const y = Math.floor(i / columns) * h;
    ctx.fillStyle = region ? `hsl(${120 * region.confidence}, 42%, 28%)` : "#303744";
    ctx.fillRect(x, y, w - 1, h - 1);
    ctx.fillStyle = "#fff";
    ctx.fillText(region ? `${Math.round(100 * region.confidence)}%` : "—", x + w / 2, y + h / 2);
  });
}

$("measure-color").addEventListener("click", async () => {
  if (scanning || !validated) return;
  const profile = JSON.parse(validated);
  scanning = true;
  canceled = false;
  const actions = ["auto", "measure-color", "review", "grid", "point", "clear", "import", "freeze"];
  for (const id of actions) $(id).disabled = true;
  $("cancel-auto").disabled = false;
  $("export-color").disabled = true;
  $("apply-regional").disabled = true;
  $("color-status").textContent = "Measuring black baseline…";
  try {
    await configureMeasurement();
    const baseline = await capturePatch([0, 0, 0], profile);
    const patches = [];
    const patterns = [
      [188,0,0], [0,188,0], [0,0,188], [188,188,0], [0,188,188],
      [188,0,188], [188,188,188], [128,128,128], [96,96,96],
    ];
    for (const rgb of patterns) {
      $("color-status").textContent = `Measuring color patch ${patches.length + 1} of ${patterns.length}…`;
      const {samples} = await capturePatch(rgb, profile);
      patches.push({expected: rgb.map(linearize), samples});
    }
    regional = await (await request("/api/v1/calibration/regional/fit", {
      method: "POST", headers: {"Content-Type":"application/json"},
      body: JSON.stringify({grid: baseline.grid, black: baseline.samples, patches}),
    })).json();
    const usable = regional.regions.filter(Boolean).length;
    drawRegions(regional);
    $("export-color").disabled = !usable;
    $("apply-regional").disabled = !usable;
    $("color-status").textContent = `${usable} of ${regional.regions.length} regions fitted. Unmeasurable regions are left unset. Apply the correction for this run or download it for future startup.`;
  } catch (error) {
    $("color-status").textContent = error.message;
  } finally {
    await request(patternPath, {method:"DELETE"}).catch(() => {});
    scanning = false;
    for (const id of actions) $(id).disabled = false;
    $("measure-color").disabled = !validated;
    $("cancel-auto").disabled = true;
  }
});

$("export-color").addEventListener("click", () => {
  if (!regional) return;
  const url = URL.createObjectURL(new Blob([JSON.stringify({color:{regional}}, null, 2) + "\n"], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "vision-regional-color.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
});

$("apply-regional").addEventListener("click", async () => {
  if (!regional || scanning) return;
  try {
    await request("/api/v1/color/regional", {
      method: "PUT", headers: {"Content-Type":"application/json"}, body: JSON.stringify(regional),
    });
    $("color-status").textContent = "Regional correction queued for the next frame. Open Color to compare it with the camera samples.";
  } catch (error) {
    $("color-status").textContent = error.message;
  }
});
