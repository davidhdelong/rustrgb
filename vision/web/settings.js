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

function selectedCamera() {
  const name = $("camera-profile").value;
  return name ? backup.camera_profiles[name] : backup.camera;
}

function showCamera() {
  const camera = selectedCamera();
  $("camera-mode").textContent = `${camera.backend} · ${camera.size.join(" × ")}`;
  $("camera-fps").value = camera.fps;
}

$("camera-profile").addEventListener("change", showCamera);
$("loss-mode").addEventListener("change", updateConditions);
$("output-enabled").addEventListener("change", updateConditions);
$("edit-settings").addEventListener("submit", async event => {
  event.preventDefault();
  const status = $("edit-status");
  const button = $("download-settings");
  const mode = $("loss-mode").value;
  const selected = $("camera-profile").value || null;
  const presetName = $("camera-profile-name").value.trim() || selected;
  const layout = $("layout-profile").value || null;
  const camera = {...selectedCamera(), fps:$("camera-fps").valueAsNumber};
  const newCamera = selected !== backup.active_camera_profile;
  const newLayout = layout !== backup.active_led_layout;
  const draft = {
    ...backup,
    camera: presetName ? backup.camera : camera,
    camera_profiles: presetName ? {...backup.camera_profiles, [presetName]:camera} : backup.camera_profiles,
    active_camera_profile: presetName,
    active_led_layout: layout,
    active_color_profile: $("color-profile").value || null,
    calibration_profile: newCamera ? null : backup.calibration_profile,
    camera_timeout_ms: $("camera-timeout").valueAsNumber,
    reconnect_ms: $("reconnect").valueAsNumber,
    output_enabled: !(newCamera || newLayout) && $("output-enabled").checked,
    destination: $("destination").value.trim() || null,
    output_fps: $("output-fps").valueAsNumber,
    on_camera_loss: mode === "release" ? {mode} : {mode, duration_ms:$("loss-time").valueAsNumber},
    on_shutdown: $("shutdown").value,
    timing: {
      ...backup.timing,
      attack_ms: $("attack-ms").valueAsNumber,
      decay_ms: $("decay-ms").valueAsNumber,
      scene_threshold: $("scene-threshold").valueAsNumber,
      dark_multiplier: $("dark-multiplier").valueAsNumber,
      screen_off_ms: $("screen-off-ms").valueAsNumber,
      suppress_flashes: $("suppress-flashes").checked,
    },
    black_bars: {
      ...backup.black_bars,
      enabled: $("bars-enabled").checked,
      dark_luminance: $("bar-dark").valueAsNumber,
      min_picture_luminance: $("picture-min").valueAsNumber,
      bright_fraction_in_bar: $("bar-bright-fraction").valueAsNumber,
      acquire_ms: $("bars-acquire").valueAsNumber,
      release_ms: $("bars-release").valueAsNumber,
      max_crop: $("bars-max-crop").valueAsNumber,
    },
    web_bind: $("web-bind").value.trim(),
    web_port: $("web-port").valueAsNumber,
    log_level: $("log-level").value,
  };
  button.disabled = true;
  status.textContent = "Validating settings…";
  try {
    const config = await normalize(JSON.stringify(draft));
    download(config, "vision-config-edited.json");
    status.textContent = newCamera || newLayout
      ? "Settings downloaded with UDP disabled. Verify calibration and strip order for the new selection before enabling output."
      : "Settings downloaded. Apply the file with --apply-config, then restart Vision.";
  } catch (error) {
    status.textContent = error.message;
  } finally {
    button.disabled = false;
  }
});

Promise.all([fetch("/api/v1/config"), fetch("/api/v1/color/profiles")]).then(async ([config, profiles]) => {
  if (!config.ok || !profiles.ok) throw new Error("Could not load startup configuration or color profiles.");
  return Promise.all([config.json(), profiles.json()]);
}).then(([config, profiles]) => {
  $("color-profile").append(...Object.keys(profiles).map(name => new Option(name, name)));
  $("color-profile").value = config.active_color_profile ?? "";
  backup = config;
  const cameras = Object.keys(config.camera_profiles);
  const layouts = Object.keys(config.led_layouts);
  $("camera-profile").append(...cameras.map(name => new Option(name, name)));
  $("layout-profile").append(...layouts.map(name => new Option(name, name)));
  $("camera-profile").value = config.active_camera_profile ?? "";
  $("layout-profile").value = config.active_led_layout ?? "";
  showCamera();
  $("camera-timeout").value = config.camera_timeout_ms;
  $("reconnect").value = config.reconnect_ms;
  $("output-enabled").checked = config.output_enabled;
  $("destination").value = config.destination ?? "";
  $("output-fps").value = config.output_fps;
  $("loss-mode").value = config.on_camera_loss.mode;
  $("loss-time").value = config.on_camera_loss.duration_ms ?? 250;
  $("shutdown").value = config.on_shutdown;
  $("attack-ms").value = config.timing.attack_ms;
  $("decay-ms").value = config.timing.decay_ms;
  $("scene-threshold").value = config.timing.scene_threshold;
  $("dark-multiplier").value = config.timing.dark_multiplier;
  $("screen-off-ms").value = config.timing.screen_off_ms;
  $("suppress-flashes").checked = config.timing.suppress_flashes;
  $("bars-enabled").checked = config.black_bars.enabled;
  $("bar-dark").value = config.black_bars.dark_luminance;
  $("picture-min").value = config.black_bars.min_picture_luminance;
  $("bar-bright-fraction").value = config.black_bars.bright_fraction_in_bar;
  $("bars-acquire").value = config.black_bars.acquire_ms;
  $("bars-release").value = config.black_bars.release_ms;
  $("bars-max-crop").value = config.black_bars.max_crop;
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
