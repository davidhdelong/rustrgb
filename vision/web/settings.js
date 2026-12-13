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

function updateConditions() {
  const releasing = $("loss-mode").value === "release";
  $("loss-time-field").hidden = releasing;
  $("loss-time").disabled = releasing;
  $("destination").required = $("output-enabled").checked;
}

async function normalize(body) {
  const response = await fetch("/api/v1/config/validate", {
    method: "POST", headers: {"Content-Type":"application/json"}, body,
  });
  const result = await response.json();
  if (!response.ok) throw new Error(result.error || "Configuration is invalid.");
  return result;
}

$("loss-mode").addEventListener("change", updateConditions);
$("output-enabled").addEventListener("change", updateConditions);
$("edit-settings").addEventListener("submit", async event => {
  event.preventDefault();
  const status = $("edit-status");
  const button = $("download-settings");
  const mode = $("loss-mode").value;
  const draft = {
    ...backup,
    camera: {...backup.camera, fps:$("camera-fps").valueAsNumber},
    camera_timeout_ms: $("camera-timeout").valueAsNumber,
    reconnect_ms: $("reconnect").valueAsNumber,
    output_enabled: $("output-enabled").checked,
    destination: $("destination").value.trim() || null,
    output_fps: $("output-fps").valueAsNumber,
    on_camera_loss: mode === "release" ? {mode} : {mode, duration_ms:$("loss-time").valueAsNumber},
    on_shutdown: $("shutdown").value,
    web_bind: $("web-bind").value.trim(),
    web_port: $("web-port").valueAsNumber,
    log_level: $("log-level").value,
  };
  button.disabled = true;
  status.textContent = "Validating settings…";
  try {
    const config = await normalize(JSON.stringify(draft));
    download(config, "vision-config-edited.json");
    status.textContent = "Settings downloaded. Apply the file with --apply-config, then restart Vision.";
  } catch (error) {
    status.textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

fetch("/api/v1/config").then(response => {
  if (!response.ok) throw new Error("Could not load startup configuration.");
  return response.json();
}).then(config => {
  backup = config;
  $("camera-mode").textContent = `${config.camera.backend} · ${config.camera.size.join(" × ")}`;
  $("camera-fps").value = config.camera.fps;
  $("camera-timeout").value = config.camera_timeout_ms;
  $("reconnect").value = config.reconnect_ms;
  $("output-enabled").checked = config.output_enabled;
  $("destination").value = config.destination ?? "";
  $("output-fps").value = config.output_fps;
  $("loss-mode").value = config.on_camera_loss.mode;
  $("loss-time").value = config.on_camera_loss.duration_ms ?? 250;
  $("shutdown").value = config.on_shutdown;
  $("web-bind").value = config.web_bind;
  $("web-port").value = config.web_port;
  $("log-level").value = config.log_level;
  updateConditions();
  $("startup-fields").disabled = false;
  $("backup").disabled = false;
}).catch(error => { $("edit-status").textContent = error.message; });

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
    const result = await normalize(await file.text());
    if (id !== ticket) return;
    normalized = result;
    $("validated").disabled = false;
    $("status").textContent = "Configuration fields are valid. Run --check-config locally to check referenced calibration files.";
  } catch (error) {
    if (id === ticket) $("status").textContent = error.message;
  }
});
