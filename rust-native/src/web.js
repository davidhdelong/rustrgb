(() => {
  const feedback = document.querySelector("[data-feedback]");
  const light = document.querySelector("[data-light]");
  const preview = document.querySelector("[data-preview]");

  function announce(message, error = false, target = feedback) {
    target.textContent = message;
    target.toggleAttribute("data-error", error);
    target.hidden = !message;
  }

  function request(path, options = {}) {
    if (typeof AbortSignal.timeout === "function") {
      options.signal = AbortSignal.timeout(5000);
    }
    return fetch(path, options);
  }

  function updateUptime(seconds) {
    const display = document.querySelector(".live-uptime");
    const pad = value => String(value).padStart(2, "0");
    display.lastElementChild.textContent = [
      Math.floor(seconds / 86400) + "d",
      pad(Math.floor(seconds / 3600) % 24) + "h",
      pad(Math.floor(seconds / 60) % 60) + "m",
      pad(seconds % 60) + "s",
    ].join(" ");
    display.hidden = false;
  }

  let generation = 0;
  let saving = false;
  let polling = false;
  let acceptLightState = () => {};

  if (light) {
    const fields = ["on", "brightness", "rgb", "white"];
    const input = name => light.elements.namedItem(name);
    const value = name => name === "on" ? String(Number(input(name).checked)) : input(name).value;
    const edits = new Map();
    const previewState = preview.querySelector("[data-power]");
    const swatch = preview.querySelector("[data-swatch]");
    const colorLabel = preview.querySelector("[data-rgb]");
    const whiteLabel = preview.querySelector("[data-white]");
    const brightnessLabel = light.querySelector("[data-brightness]");
    const apply = light.querySelector("button");
    let timer;
    let segmentOn = preview.dataset.segmentOn === "true";
    let baseline = Object.fromEntries(fields.map(name => [name, input("shown_" + name).value]));
    baseline.rgb = baseline.rgb.toLowerCase();

    function renderPreview() {
      const color = value("rgb");
      const white = Number(value("white"));
      const on = value("on") === "1" && segmentOn;
      const rgb = [1, 3, 5].map(offset => parseInt(color.slice(offset, offset + 2), 16));
      const glow = rgb.map(channel => Math.round(channel + (255 - channel) * white / 255));
      const level = Math.max(...rgb, white) * Number(value("brightness")) / (255 * 255);
      preview.style.setProperty("--preview", on ? "rgb(" + glow.join(" ") + ")" : "#252c3a");
      preview.style.setProperty("--glow-opacity", on ? Math.sqrt(level) * 0.7 : 0.35);
      swatch.style.setProperty("--swatch", color);
      colorLabel.textContent = color.toUpperCase();
      whiteLabel.textContent = "White " + white + "/255";
      brightnessLabel.textContent = Math.round(Number(value("brightness")) * 100 / 255) + "%";
      previewState.textContent = on ? "On" : "Off";
    }

    acceptLightState = (state, sent = new Map()) => {
      const segment = state.seg[0];
      const [red, green, blue, white] = segment.col[0];
      const hex = channel => channel.toString(16).padStart(2, "0");
      baseline = {
        on: String(Number(state.on)),
        brightness: String(state.bri),
        rgb: "#" + hex(red) + hex(green) + hex(blue),
        white: String(white),
      };
      segmentOn = segment.on;
      for (const name of fields) {
        if (sent.has(name) && edits.get(name) === sent.get(name)) edits.delete(name);
        input("shown_" + name).value = baseline[name];
        if (edits.has(name)) continue;
        if (name === "on") input(name).checked = baseline[name] === "1";
        else input(name).value = baseline[name];
      }
      renderPreview();
    };

    async function save() {
      if (saving) return;
      const sent = new Map([...edits].filter(([, edit]) => edit.committed));
      if (!sent.size) return;
      const body = new URLSearchParams();
      for (const name of fields) {
        body.set("shown_" + name, baseline[name]);
        body.set(name, sent.has(name) ? value(name) : baseline[name]);
      }

      saving = true;
      generation++;
      let succeeded = false;
      try {
        const response = await request("/light", {
          method: "POST",
          headers: {Accept: "application/json"},
          body,
        });
        const state = await response.json();
        if (!response.ok) {
          announce(state.error || "Could not apply your changes. Try again.", true);
          apply.hidden = false;
          return;
        }
        acceptLightState(state, sent);
        announce("");
        apply.hidden = true;
        succeeded = true;
      } catch {
        announce("Could not reach the controller to apply your changes. Try again.", true);
        apply.hidden = false;
      } finally {
        saving = false;
        // Only send again if a newer edit arrived while the request was in progress.
        if (succeeded && [...edits].some(([, edit]) => edit.committed)) queueSave();
      }
    }

    function queueSave() {
      clearTimeout(timer);
      timer = setTimeout(save, 160);
    }

    for (const name of fields) {
      input(name).addEventListener("input", () => {
        edits.set(name, {committed: false});
        renderPreview();
      });
      input(name).addEventListener("change", () => {
        edits.set(name, {committed: true});
        renderPreview();
        queueSave();
      });
    }
    light.addEventListener("submit", event => {
      event.preventDefault();
      for (const name of fields) {
        if (edits.has(name) || value(name) !== baseline[name]) edits.set(name, {committed: true});
      }
      clearTimeout(timer);
      save();
    });
    apply.hidden = true;
  }

  async function refresh() {
    if (document.hidden || polling || saving) return;
    polling = true;
    const started = generation;
    try {
      const response = await request(light ? "/json" : "/json/info");
      if (!response.ok) return;
      const data = await response.json();
      if (light && !saving && started === generation) acceptLightState(data.state);
      updateUptime(light ? data.info.uptime : data.uptime);
    } catch {
      // Keep the last known state until the next successful poll.
    } finally {
      polling = false;
    }
  }

  for (const form of document.querySelectorAll("[data-setting]")) {
    const status = document.createElement("p");
    status.className = "notice setting-feedback";
    status.setAttribute("role", "status");
    status.hidden = true;
    form.append(status);
    form.addEventListener("submit", async event => {
      event.preventDefault();
      const button = form.querySelector("button");
      if (button.disabled) return;
      button.disabled = true;
      try {
        const response = await request(form.action, {
          method: "POST",
          body: new URLSearchParams(new FormData(form)),
        });
        const document = new DOMParser().parseFromString(await response.text(), "text/html");
        const message = document.querySelector("[role=status]:not([hidden]), main .compact h1");
        announce(message?.textContent || (response.ok ? "Settings saved." : "Could not save settings."), !response.ok, status);
      } catch {
        announce("Could not reach the controller. Try again.", true, status);
      } finally {
        button.disabled = false;
      }
    });
  }

  refresh();
  setInterval(refresh, 2500);
  document.addEventListener("visibilitychange", refresh);
})();
