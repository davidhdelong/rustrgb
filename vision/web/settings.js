const $ = id => document.getElementById(id);
let backup;
let normalized;
let ticket = 0;

function download(value, filename) {
  const url = URL.createObjectURL(new Blob([JSON.stringify(value, null, 2) + "\n"], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = filename;
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
}

$("backup").addEventListener("click", () => {
  if (backup) download(backup, "vision-config-backup.json");
});
$("validated").addEventListener("click", () => {
  if (normalized) download(normalized, "vision-config-validated.json");
});

fetch("/api/v1/config").then(response => {
  if (!response.ok) throw new Error("Could not load startup configuration.");
  return response.json();
}).then(config => {
  backup = config;
  const values = [
    ["Camera", config.camera.backend],
    ["Capture size", config.camera.size.join(" × ")],
    ["Requested capture rate", `${config.camera.fps} FPS`],
    ["Listen address", `${config.web_bind} · port ${config.web_port}`],
    ["Controller", config.output_enabled ? config.destination : "UDP output disabled"],
    ["Output rate", `${config.output_fps} FPS`],
    ["On camera loss", config.on_camera_loss.mode],
    ["Log level", config.log_level],
  ];
  $("settings").replaceChildren(...values.flatMap(([name, value]) => {
    const key = document.createElement("dt");
    const detail = document.createElement("dd");
    key.textContent = name;
    detail.textContent = value;
    return [key, detail];
  }));
  $("backup").disabled = false;
}).catch(error => { $("status").textContent = error.message; });

fetch("/api/v1/mode").then(response => {
  if (!response.ok) return null;
  return response.json();
}).then(mode => {
  if (!mode?.configuration_recovered) return;
  $("recovery").textContent = "Vision started from the previous configuration with UDP output disabled because the startup file was missing or damaged.";
  $("recovery").hidden = false;
}).catch(() => {});

$("file").addEventListener("change", async () => {
  const id = ++ticket;
  normalized = null;
  $("validated").disabled = true;
  const file = $("file").files?.[0];
  if (!file) return;
  if (file.size > 1048576) {
    $("status").textContent = "Configuration exceeds 1 MiB.";
    return;
  }
  $("status").textContent = "Checking configuration…";
  try {
    const response = await fetch("/api/v1/config/validate", {
      method: "POST", headers: {"Content-Type":"application/json"}, body: await file.text(),
    });
    const result = await response.json();
    if (id !== ticket) return;
    if (!response.ok) throw new Error(result.error || "Configuration is invalid.");
    normalized = result;
    $("validated").disabled = false;
    $("status").textContent = "Configuration fields are valid. Run --check-config locally to check referenced calibration files.";
  } catch (error) {
    if (id === ticket) $("status").textContent = error.message;
  }
});
