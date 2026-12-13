const canvas = document.getElementById("calibration-screen");
const form = document.getElementById("display-pair");
const status = document.getElementById("display-state");
const context = canvas.getContext("2d", {alpha: false});
let socket;
let command;
let paintVersion = 0;
let lastDimensions;

function fullscreen() {
  return document.fullscreenElement || document.webkitFullscreenElement;
}

function paint() {
  const scale = window.devicePixelRatio || 1;
  const width = Math.round(canvas.clientWidth * scale);
  const height = Math.round(canvas.clientHeight * scale);
  const screen = [window.screen.width, window.screen.height].map(side => Math.round(side * scale));
  if (command && lastDimensions
      && (lastDimensions[0] !== width || lastDimensions[1] !== height)) {
    socket.close();
    command = null;
  }
  lastDimensions = [width, height];
  if (canvas.width !== width || canvas.height !== height) {
    canvas.width = width;
    canvas.height = height;
  }
  const target = command && command.target;
  context.fillStyle = target && target.kind === "patch" ? "rgb(" + target.rgb.join(",") + ")" : "#000";
  context.fillRect(0, 0, width, height);
  if (target && target.kind === "marker") {
    context.fillStyle = "#fff";
    context.beginPath();
    context.ellipse(target.x * width, target.y * height, .028 * width, .028 * height, 0, 0, 2 * Math.PI);
    context.fill();
  }
  if (target && target.kind === "checkerboard") {
    context.fillStyle = "#fff";
    for (let y = 0; y < 8; y++) for (let x = 0; x < 12; x++) {
      if ((x + y) % 2 === 0) context.fillRect(x * width / 12, y * height / 8, width / 12, height / 8);
    }
  }
  if (target && target.kind === "boundary") {
    context.fillStyle = "#fff";
    for (const inset of [.008, .04]) {
      const x = inset * width;
      const y = inset * height;
      const w = (1 - 2 * inset) * width;
      const h = (1 - 2 * inset) * height;
      const dx = .008 * width;
      const dy = .008 * height;
      context.fillRect(x, y, w, dy);
      context.fillRect(x, y + h - dy, w, dy);
      context.fillRect(x, y + dy, dx, h - 2 * dy);
      context.fillRect(x + w - dx, y + dy, dx, h - 2 * dy);
    }
  }
  if (target && target.kind === "ramp") {
    for (let i = 0; i < 16; i++) {
      const level = 17 * i;
      context.fillStyle = "rgb(" + [level, level, level].join(",") + ")";
      context.fillRect(i * width / 16, 0, width / 16, height);
    }
  }
  if (target && target.kind === "gray_code") {
    context.fillStyle = "#fff";
    const length = target.vertical ? width : height;
    for (let i = 0; i < 256; i++) {
      const lit = Boolean((i ^ (i >> 1)) & (1 << target.bit));
      if (lit === target.inverse) continue;
      const a = Math.round(i * length / 256);
      const b = Math.round((i + 1) * length / 256);
      if (target.vertical) context.fillRect(a, 0, b - a, height);
      else context.fillRect(0, a, width, b - a);
    }
  }
  const version = ++paintVersion;
  if (!command) return;
  const id = command.id;
  requestAnimationFrame(function () {
    requestAnimationFrame(function () {
      if (version === paintVersion && !document.hidden && fullscreen() && socket.readyState === WebSocket.OPEN) {
        socket.send(JSON.stringify({type:"acknowledge", id:id, dimensions:[width, height], screen:screen}));
      }
    });
  });
}

function disconnected(message) {
  command = null;
  form.hidden = false;
  status.textContent = message;
  paint();
}

form.addEventListener("submit", function (event) {
  event.preventDefault();
  const root = document.documentElement;
  const enter = root.requestFullscreen || root.webkitRequestFullscreen;
  if (!enter) {
    status.textContent = "Fullscreen is unavailable. Use the downloadable calibration video.";
    return;
  }
  let fullscreenRequest;
  try {
    fullscreenRequest = fullscreen() ? null : enter.call(root);
  } catch (_) {
    disconnected("Could not enter fullscreen.");
    return;
  }
  const code = document.getElementById("display-code").value.trim().toLowerCase();
  Promise.resolve(fullscreenRequest).then(function () {
    if (socket) socket.close();
    const protocol = location.protocol === "https:" ? "wss:" : "ws:";
    const connection = new WebSocket(protocol + "//" + location.host + "/api/v1/calibration/display/socket");
    socket = connection;
    let failure = "Display disconnected. Ask for a new pairing code.";
    connection.onopen = function () { connection.send(JSON.stringify({type:"pair", code:code})); };
    connection.onmessage = function (event) {
      if (socket !== connection) return;
      const message = JSON.parse(event.data);
      if (message.type === "paired") {
        form.hidden = true;
        status.textContent = "";
        document.getElementById("display-code").value = "";
      } else if (message.type === "invalid_code") {
        failure = "The code expired or was already used.";
        disconnected(failure);
      } else if (message.type === "pattern") {
        command = message.command;
        paint();
      }
    };
    connection.onclose = function () {
      if (socket === connection) disconnected(failure);
    };
  }).catch(function () {
    disconnected("Could not enter fullscreen.");
  });
});

function onFullscreenChange() {
  if (!fullscreen() && socket) socket.close();
  paint();
}
window.addEventListener("resize", paint);
document.addEventListener("fullscreenchange", onFullscreenChange);
document.addEventListener("webkitfullscreenchange", onFullscreenChange);
document.addEventListener("visibilitychange", function () {
  if (document.hidden && socket) socket.close();
  paint();
});
paint();
