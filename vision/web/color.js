const $ = id => document.getElementById(id);
const fields = new Map();
let active;
let profiles;
let parkedRegional;
let points = [];
let awaiting = null;

async function json(path, options) {
  const response = await fetch(path, options);
  if (!response.ok) {
    const result = await response.json().catch(() => ({}));
    throw new Error(result.error || `Request failed (${response.status})`);
  }
  return response.json();
}

function field(parent, key, title, min, max, step) {
  const label = document.createElement("label");
  label.textContent = title + " ";
  const input = document.createElement("input");
  input.type = "number";
  input.required = true;
  input.min = min;
  input.max = max;
  input.step = step;
  label.append(input);
  $(parent).append(label);
  fields.set(key, input);
}

for (const args of [
  ["brightness", "Brightness", 0, 4, .01],
  ["saturation", "Saturation", 0, 3, .01],
  ["contrast", "Contrast", .1, 4, .01],
  ["highlight_knee", "Highlight knee", 0, 1, .01],
  ["highlight_compression", "Highlight compression", 0, 16, .01],
  ["near_black", "Near-black cutoff", 0, .25, .001],
  ["pwm_limit", "Output ceiling", 0, 1, .01],
]) field("global", ...args);
for (const [i, channel] of ["Red", "Green", "Blue"].entries()) {
  field("advanced", `black.${i}`, `${channel} black level`, 0, .9, "any");
  field("advanced", `response_gamma.${i}`, `${channel} gamma`, .25, 4, "any");
  field("advanced", `white_balance.${i}`, `${channel} white balance`, .25, 4, "any");
  for (const [j, input] of ["red", "green", "blue"].entries()) {
    field("advanced", `matrix.${i}.${j}`, `${channel} output from ${input}`, -4, 4, "any");
  }
}

function regionState() {
  const regions = active?.regional?.regions.filter(Boolean).length;
  $("regional").textContent = regions ? `${regions} regional corrections enabled` : "Regional correction disabled";
  $("toggle-region").textContent = regions ? "Disable regional correction" : "Restore regional correction";
  $("toggle-region").disabled = !regions && !parkedRegional;
}

function populate(settings) {
  active = structuredClone(settings);
  for (const [key, input] of fields) {
    input.value = key.split(".").reduce((value, part) => value[part], active);
  }
  regionState();
}

function draft() {
  const result = structuredClone(active);
  for (const [key, input] of fields) {
    const route = key.split(".");
    const leaf = route.pop();
    const parent = route.reduce((value, part) => value[part], result);
    parent[leaf] = Number(input.value);
  }
  return result;
}

async function apply(settings, method = "/api/v1/color") {
  try {
    const data = await json(method, {
      method: "PUT", headers: {"Content-Type":"application/json"}, body: JSON.stringify(settings),
    });
    awaiting = data.revision;
    $("status").textContent = "Waiting for the next camera frame…";
    return true;
  } catch (error) { $("status").textContent = error.message; return false; }
}

$("settings").addEventListener("submit", async event => {
  event.preventDefault();
  if (!active) return;
  const settings = draft();
  if (await apply(settings)) populate(settings);
});
$("profile").addEventListener("change", () => {
  const profile = profiles?.[$("profile").value];
  if (profile) populate(profile);
});
$("toggle-region").addEventListener("click", async () => {
  if (!active) return;
  const regional = active.regional ? null : parkedRegional;
  if (await apply(regional, "/api/v1/color/regional")) {
    if (active.regional) parkedRegional = active.regional;
    active.regional = regional;
    regionState();
  }
});
function downloadColor(value, filename) {
  const data = JSON.stringify(value, null, 2) + "\n";
  const url = URL.createObjectURL(new Blob([data], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}

$("download").addEventListener("click", () => {
  if (active && $("settings").reportValidity()) downloadColor({color:draft()}, "vision-color.json");
});

$("download-profile").addEventListener("click", async () => {
  if (!active || !$("settings").reportValidity()) return;
  const name = $("profile-name").value.trim();
  if (!name) {
    $("status").textContent = "Enter a name for the color profile.";
    return;
  }
  const color = draft();
  const button = $("download-profile");
  button.disabled = true;
  try {
    const config = await json("/api/v1/config");
    config.color_profiles = {...config.color_profiles, [name]:color};
    config.active_color_profile = name;
    const validated = await json("/api/v1/config/validate", {
      method:"POST", headers:{"Content-Type":"application/json"}, body:JSON.stringify(config),
    });
    downloadColor(validated, "vision-config-with-color-profile.json");
    $("status").textContent = `Downloaded a startup configuration with ${name} selected.`;
  } catch (error) {
    $("status").textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

function draw(id, colors) {
  const canvas = $(id);
  const ctx = canvas.getContext("2d");
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  ctx.strokeStyle = "#344559";
  ctx.strokeRect(14, 14, w - 28, h - 28);
  points.forEach(([x, y], i) => {
    ctx.fillStyle = colors[i] ? `rgb(${colors[i].map(v => Math.round(255 * (v / 255) ** (1 / 2.2))).join(",")})` : "#344559";
    ctx.beginPath();
    ctx.arc(14 + x * (w - 28), 14 + y * (h - 28), 3, 0, 2 * Math.PI);
    ctx.fill();
  });
}

const mode = json("/api/v1/mode").then(mode => {
  const edges = [t => [t,0], t => [1,t], t => [1-t,1], t => [0,1-t]];
  if (mode.led_layout) {
    const side = {top:0, right:1, bottom:2, left:3};
    points = mode.led_layout.map(zone => zone.area
      ? [zone.area.x + zone.area.width / 2, zone.area.y + zone.area.height / 2]
      : edges[side[zone.edge]]((zone.start + zone.end) / 2));
    return;
  }
  const ordered = mode.counts.flatMap((count, edge) => Array.from({length:count}, (_, i) => edges[edge]((i + .5) / count)));
  ordered.push(...ordered.splice(0, mode.start_index));
  points = mode.clockwise ? ordered : [ordered[0], ...ordered.slice(1).reverse()];
});
Promise.all([json("/api/v1/color"), json("/api/v1/color/profiles"), mode]).then(([current, named]) => {
  profiles = named;
  for (const name of Object.keys(named)) $("profile").add(new Option(name, name));
  populate(current.settings);
  $("status").textContent = "";
}).catch(error => { $("status").textContent = error.message; });

const stream = new EventSource("/api/v1/events");
stream.addEventListener("status", event => {
  const status = JSON.parse(event.data);
  draw("before", status.before_color);
  draw("after", status.leds);
  if (awaiting !== null && status.live && status.color_revision >= awaiting) {
    $("status").textContent = "Color settings applied.";
    awaiting = null;
  }
});
