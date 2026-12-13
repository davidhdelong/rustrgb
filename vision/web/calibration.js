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
  const response = await fetch(path, options);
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

const patternPath = "/api/v1/calibration/pattern";
let scanning = false;
let canceled = false;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

async function observe(target) {
  const command = await (await request(patternPath, {
    method: "POST",
    headers: {"Content-Type":"application/json"},
    body: JSON.stringify(target),
  })).json();
  const deadline = performance.now() + 10000;
  while (!canceled && performance.now() < deadline) {
    await sleep(150);
    if (canceled) break;
    const response = await request(`${patternPath}/${command.id}/result`);
    if (response.status === 200) return (await response.json()).observation;
  }
  throw new Error(canceled ? "Scan stopped." : "No fresh camera frame. Check that the TV page is following calibration.");
}

$("auto").addEventListener("click", async () => {
  if (scanning || !capture) return;
  scanning = true;
  canceled = false;
  $("auto").disabled = true;
  $("cancel-auto").disabled = false;
  for (const id of ["grid", "point", "clear", "import", "freeze", "review"]) $(id).disabled = true;
  invalidate();
  try {
    say("Waiting for the TV page and a black baseline.");
    await observe({kind:"black"});
    let missed = 0;
    for (let index = 0; index < points.length && !canceled; index++) {
      if (index && index % 40 === 0) await observe({kind:"black"});
      $("point").value = index + 1;
      say(`Locating point ${index + 1} of ${points.length}…`);
      const x = (index % grid[0]) / (grid[0] - 1);
      const y = Math.floor(index / grid[0]) / (grid[1] - 1);
      try {
        const observation = await observe({kind:"marker", x, y});
        points[index] = observation.point;
        render();
      } catch (error) {
        if (!/insufficient contrast|too much of the image|too small or ambiguous/.test(error.message)) throw error;
        missed++;
      }
    }
    if (!canceled) say(`Scan finished. ${missed} points need manual verification. Validate coverage before exporting.`);
  } catch (error) {
    say(canceled ? "Scan stopped." : error.message);
  } finally {
    await request(patternPath, {method:"DELETE"}).catch(() => {});
    scanning = false;
    for (const id of ["auto", "grid", "point", "clear", "import", "freeze", "review"]) $(id).disabled = false;
    $("cancel-auto").disabled = true;
  }
});
$("cancel-auto").addEventListener("click", () => {
  canceled = true;
  say("Scan stopped.");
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
  throw new Error(canceled ? "Color measurement stopped." : "No settled camera frame. Check that the TV page is following calibration.");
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
