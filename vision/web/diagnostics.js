const $ = id => document.getElementById(id);
let report;

function metrics(data) {
  const {status, mode, layout, resources} = data;
  const interval = status.negotiated_interval;
  const negotiatedRate = interval ? `${(interval[1] / interval[0]).toFixed(2)} FPS` : "Unavailable";
  const duration = us => us == null ? "Unavailable" : `${(us / 1000).toFixed(2)} ms`;
  return [
    ["Camera", status.live ? "Live" : "Offline"],
    ["Backend", mode.backend],
    ...(mode.calibration_warnings || []).map(warning => ["Calibration startup warning", warning]),
    ["Requested camera rate", `${mode.requested_fps} FPS`],
    ["Negotiated camera rate", negotiatedRate],
    ["Frames acquired", status.captured],
    ["Frames processed", status.frames],
    ["Frames skipped", status.skipped],
    ["Invalid camera frames", status.invalid_frames],
    ["Last capture read", duration(status.capture_read_us)],
    ["Last interval between captured frames", duration(status.capture_interval_us)],
    ["Last processing time", status.live ? duration(status.processing_us) : "Unavailable"],
    ["UDP frames sent by Vision", status.sent],
    ["Fallback frames sent", status.fallback_sent],
    ["Network errors", status.network_errors],
    ["CPU", resources.cpu_percent == null ? "Unavailable" : `${resources.cpu_percent.toFixed(1)}%`],
    ["Resident memory", resources.resident_bytes == null ? "Unavailable" : `${(resources.resident_bytes / 1048576).toFixed(1)} MiB`],
    ["LED zones without complete coverage", layout?.missing_coverage ?? "Unavailable"],
    ["Reconnections", status.reconnects],
  ];
}

async function refresh() {
  $("refresh").disabled = true;
  try {
    const response = await fetch("/api/v1/diagnostics");
    if (!response.ok) throw new Error("Diagnostic report unavailable.");
    report = await response.json();
    const fields = metrics(report).flatMap(([label, value]) => {
      const name = document.createElement("dt");
      const detail = document.createElement("dd");
      name.textContent = label;
      detail.textContent = String(value);
      return [name, detail];
    });
    $("metrics").replaceChildren(...fields);
    const events = report.events.map(event => {
      const row = document.createElement("li");
      const time = new Date(event.unix_ms).toLocaleTimeString();
      const repeat = event.repeats > 1 ? ` ×${event.repeats}` : "";
      row.textContent = `${time} · ${event.category} · ${event.status}${repeat}`;
      return row;
    }).reverse();
    $("events").replaceChildren(...events);
    $("status").textContent = report.events.length ? "" : "No runtime events recorded.";
    $("download").disabled = false;
  } catch (error) {
    $("status").textContent = error.message;
  } finally {
    $("refresh").disabled = false;
  }
}
$("refresh").addEventListener("click", refresh);
$("download").addEventListener("click", () => {
  if (!report) return;
  const url = URL.createObjectURL(new Blob([JSON.stringify(report, null, 2)], {type:"application/json"}));
  const link = document.createElement("a");
  link.href = url;
  link.download = "vision-diagnostics.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 5000);
});
refresh();
