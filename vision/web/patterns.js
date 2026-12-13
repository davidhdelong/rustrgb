const $ = id => document.getElementById(id);
const screen = $("screen");
const ctx = screen.getContext("2d", {alpha: false});
const {width: w, height: h} = screen;
const colors = {black:[0,0,0], white:[1,1,1], red:[1,0,0], green:[0,1,0], blue:[0,0,1],
  cyan:[0,1,1], magenta:[1,0,1], yellow:[1,1,0]};
function draw() {
  const type = $("pattern").value;
  const level = Math.round(255 * Number($("level").value) / 100);
  ctx.fillStyle = "#000";
  ctx.fillRect(0, 0, w, h);
  ctx.fillStyle = `rgb(${(colors[type] || colors.white).map(n => n * level).join(",")})`;
  if (colors[type]) ctx.fillRect(0, 0, w, h);
  if (type === "checker") {
    for (let y = 0; y < 8; y++) for (let x = 0; x < 12; x++) {
      if ((x + y) % 2 === 0) ctx.fillRect(x * w / 12, y * h / 8, w / 12, h / 8);
    }
  }
  if (type === "marker") {
    const marker = Math.max(1, Math.min(187, Number($("marker").value) || 1)) - 1;
    const x = (marker % 17) * w / 16;
    const y = Math.floor(marker / 17) * h / 10;
    ctx.beginPath();
    ctx.arc(x, y, 16, 0, Math.PI * 2);
    ctx.fill();
  }
  if (type === "boundary") {
    ctx.strokeStyle = ctx.fillStyle;
    ctx.lineWidth = 8;
    ctx.strokeRect(4, 4, w - 8, h - 8);
  }
  if (type === "horizontal") for (let i = 1; i < 11; i++) ctx.fillRect(0, i * h / 11, w, 4);
  if (type === "vertical") for (let i = 1; i < 17; i++) ctx.fillRect(i * w / 17, 0, 4, h);
  if (type === "ramp") {
    for (let i = 0; i < 16; i++) {
      const gray = Math.round(level * i / 15);
      ctx.fillStyle = `rgb(${gray},${gray},${gray})`;
      ctx.fillRect(w * i / 16, 0, w / 16, h);
    }
  }
}
for (const id of ["pattern", "level", "marker"]) $(id).addEventListener("input", draw);
$("fullscreen").addEventListener("click", () => screen.requestFullscreen());
$("save").addEventListener("click", () => {
  const link = document.createElement("a");
  link.download = `rustrgb-${$("pattern").value}-${$("marker").value}-${$("level").value}.png`;
  link.href = screen.toDataURL("image/png");
  link.click();
});
draw();

let displayed;
let polling = false;
async function follow() {
  if (polling || !$("follow").checked || document.hidden) return;
  polling = true;
  try {
    const response = await fetch("/api/v1/calibration/pattern");
    if (!response.ok) return;
    const command = await response.json();
    if (!$("follow").checked || document.hidden) return;
    if (!command) {
      if (displayed !== undefined) draw();
      displayed = undefined;
      return;
    }
    if (command.id === displayed) return;
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, w, h);
    if (command.target.kind === "patch") {
      ctx.fillStyle = `rgb(${command.target.rgb.join(",")})`;
      ctx.fillRect(0, 0, w, h);
    }
    if (command.target.kind === "marker") {
      ctx.fillStyle = "#fff";
      ctx.beginPath();
      ctx.ellipse(command.target.x * w, command.target.y * h, .028 * w, .028 * h, 0, 0, 2 * Math.PI);
      ctx.fill();
    }
    // Acknowledge after giving the browser a rendering opportunity.
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    if (!$("follow").checked || document.hidden) return;
    const ack = await fetch(`/api/v1/calibration/pattern/${command.id}/ack`, {
      method: "POST",
      headers: {"Content-Type":"application/json"},
      body: "null",
    });
    if (ack.ok) displayed = command.id;
  } catch {
    displayed = undefined;
  } finally {
    polling = false;
  }
}
$("follow").addEventListener("change", () => {
  displayed = undefined;
  if ($("follow").checked) follow();
  else draw();
});
setInterval(follow, 140);
