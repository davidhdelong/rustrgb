(() => {
  const feedback = document.querySelector("[data-feedback]");
  const light = document.querySelector("[data-light]");
  const uptime = document.querySelector(".live-uptime");
  const hex = value => value.toString(16).padStart(2, "0");
  const channels = rgb => [1, 3, 5].map(offset => parseInt(rgb.slice(offset, offset + 2), 16));

  function announce(message, error = false, target = feedback) {
    target.textContent = message;
    target.toggleAttribute("data-error", error);
    target.hidden = !message;
  }

  function request(path, options = {}) {
    if (typeof AbortSignal.timeout === "function") options.signal = AbortSignal.timeout(5000);
    return fetch(path, options);
  }

  async function jsonRequest(path, options) {
    const response = await request(path, options);
    const data = await response.json();
    if (!response.ok) throw new Error(data.error || "Controller request failed.");
    return data;
  }

  function updateUptime(seconds) {
    if (!uptime) return;
    const pad = value => String(value).padStart(2, "0");
    uptime.lastElementChild.textContent = [
      Math.floor(seconds / 86400) + "d",
      pad(Math.floor(seconds / 3600) % 24) + "h",
      pad(Math.floor(seconds / 60) % 60) + "m",
      pad(seconds % 60) + "s",
    ].join(" ");
    uptime.hidden = false;
  }

  function setupDashboard() {
    const input = name => light.elements.namedItem(name);
    const preview = light.querySelector("[data-preview]");
    const power = light.querySelector("[data-power-button]");
    const brightnessLabel = light.querySelector("[data-brightness]");
    const whiteLabel = light.querySelector("[data-white]");
    const colorLabel = light.querySelector("[data-rgb]");
    const presetLabel = light.querySelector("[data-active-preset]");
    const powerLabel = light.querySelector("[data-power]");
    const fine = light.querySelector("[data-fine-tune]");
    const prefsKey = "rustrgb-light-looks-v1";
    const presets = new Map([...light.querySelectorAll("[data-preset]")].map(button => {
      const [rgb, white] = button.dataset.rgbw.split(",");
      return [button.dataset.preset, {
        button, rgb, white: Number(white), title: button.dataset.title,
        brightness: Math.round(Number(button.dataset.percent) * 255 / 100),
      }];
    }));
    let prefs;
    try {
      prefs = JSON.parse(localStorage.getItem(prefsKey));
    } catch {
      // Controls also work with storage disabled.
    }
    const remembered = Object.fromEntries([...presets].map(([id, preset]) => {
      const saved = prefs?.brightness?.[id];
      return [id, Number.isInteger(saved) && saved >= 1 && saved <= 255 ? saved : preset.brightness];
    }));
    let confirmed = {
      on: input("shown_on").value === "1",
      segmentOn: preview.dataset.segmentOn === "true",
      segmentBrightness: Number(preview.dataset.segmentBrightness),
      brightness: Number(input("shown_brightness").value),
      rgb: input("shown_rgb").value.toLowerCase(),
      white: Number(input("shown_white").value),
    };
    const matchesPreset = (id, state) => {
      const preset = presets.get(id);
      return !!preset && state.segmentBrightness === 255 && state.rgb === preset.rgb &&
        state.white === preset.white;
    };
    const matches = [...presets.keys()].filter(id =>
      matchesPreset(id, confirmed) && remembered[id] === confirmed.brightness
    );
    if (prefs?.active === "custom" || matchesPreset(prefs?.active, confirmed)) {
      confirmed.label = prefs.active;
    } else {
      confirmed.label = matches.length === 1 ? matches[0] : "custom";
    }

    let draft = {};
    let pending = {};
    let sent;
    let timer;
    let revision = 0;
    let polling = false;
    let error;
    const view = () => ({...confirmed, ...sent, ...pending, ...draft});
    const on = state => state.on && state.segmentOn;

    function savePreferences() {
      try {
        localStorage.setItem(prefsKey, JSON.stringify({active: confirmed.label, brightness: remembered}));
      } catch {
        // Keep preferences for this page even without persistent storage.
      }
    }

    function render() {
      const state = view();
      const toPwm = channel => (channel / 255) ** 2.2;
      const rgb = channels(state.rgb).map(toPwm);
      const neutral = state.white === 0 ? Math.min(...rgb) : 0;
      const white = state.white === 0 ? neutral : toPwm(state.white);
      const color = rgb.map((channel, index) => channel - neutral + white * [1, .96, .9][index]);
      const peak = Math.max(...color);
      const level = Math.min(peak, 1) * state.brightness * state.segmentBrightness / (255 * 255);
      const lit = on(state);
      preview.style.setProperty("--glow-rgb", color.map(channel =>
        Math.round(255 * (channel / Math.max(1, peak)) ** (1 / 2.2))).join(", "));
      preview.style.setProperty("--glow-opacity", lit ? Math.sqrt(level) : 0);
      power.setAttribute("aria-pressed", String(lit));
      power.setAttribute("aria-label", lit ? "Turn backlight off" : "Turn backlight on");
      powerLabel.textContent = lit ? "On" : "Off";
      presetLabel.textContent = presets.get(state.label)?.title || "Custom";
      for (const [id, {button}] of presets) button.setAttribute("aria-pressed", String(id === state.label));

      input("on").value = Number(state.on);
      for (const field of ["brightness", "rgb", "white"]) {
        if (input(field).value !== String(state[field])) input(field).value = state[field];
      }
      const percent = Math.round(state.brightness * 100 / 255) + "%";
      brightnessLabel.textContent = percent;
      input("brightness").setAttribute("aria-valuetext", percent);
      input("brightness").style.setProperty("--fill", percent);
      colorLabel.textContent = state.rgb.toUpperCase();
      whiteLabel.textContent = state.white + " / 255";
      input("white").setAttribute("aria-valuetext", state.white + " out of 255");
      input("white").style.setProperty("--fill", state.white * 100 / 255 + "%");
    }

    function accept(state, patch) {
      const segment = state.seg[0];
      const [red, green, blue, white] = segment.col[0];
      const incoming = {
        on: state.on, segmentOn: segment.on, segmentBrightness: segment.bri,
        brightness: state.bri, rgb: "#" + hex(red) + hex(green) + hex(blue), white,
      };
      const applied = patch && Object.keys(patch).every(key =>
        key === "label" || patch[key] === incoming[key]);
      const intended = applied && patch.label ? patch.label : confirmed.label;
      incoming.label = matchesPreset(intended, incoming) ? intended : "custom";
      const changedLabel = incoming.label !== confirmed.label;
      confirmed = incoming;
      if (changedLabel) savePreferences();
      for (const field of ["on", "brightness", "rgb", "white"]) {
        input("shown_" + field).value = field === "on" ? Number(confirmed.on) : confirmed[field];
      }
      render();
    }

    function writeLight(patch) {
      const next = {...confirmed, ...patch};
      const headers = {Accept: "application/json"};
      if ("on" in patch) {
        // A single state update can power on a disabled segment and restore its look.
        const state = {v: true, on: next.on};
        if ("brightness" in patch) state.bri = next.brightness;
        const seg = {};
        if ("segmentOn" in patch) seg.on = next.segmentOn;
        if ("segmentBrightness" in patch) seg.bri = next.segmentBrightness;
        if ("rgb" in patch || "white" in patch) seg.col = [[...channels(next.rgb), next.white]];
        if (Object.keys(seg).length) state.seg = {id: 0, ...seg};
        return jsonRequest("/json/state", {
          method: "POST", headers: {...headers, "Content-Type": "application/json"}, body: JSON.stringify(state),
        });
      }
      // Existing form snapshots keep unrelated controller changes out of manual edits.
      const body = new URLSearchParams();
      for (const field of ["on", "brightness", "rgb", "white"]) {
        body.set("shown_" + field, field === "on" ? Number(confirmed.on) : confirmed[field]);
        body.set(field, field === "on" ? Number(next.on) : next[field]);
      }
      return jsonRequest("/light", {method: "POST", headers, body});
    }

    async function save() {
      if (sent || !Object.keys(pending).length) return;
      const patch = pending;
      pending = {};
      sent = patch;
      revision++;
      try {
        const state = await writeLight(patch);
        sent = null;
        accept(state, patch);
        error = undefined;
        announce("");
      } catch {
        error = "write";
        sent = null;
        announce("Could not apply the change. Checking the controller’s current state.", true);
        render();
        try {
          // Reserve the write slot during reconciliation so later edits stay queued.
          sent = {};
          accept((await jsonRequest("/json")).state, patch);
          error = "write-reconciled";
          announce("The change could not be confirmed. Showing the controller’s current state.", true);
        } catch {
          announce("Controller unavailable. Showing the last known state.", true);
        }
      } finally {
        sent = null;
        if (Object.keys(pending).length) schedule(0);
      }
    }

    function schedule(delay) {
      clearTimeout(timer);
      timer = setTimeout(save, delay);
    }

    function enqueue(patch, delay = 0) {
      Object.assign(pending, patch);
      render();
      schedule(delay);
    }

    for (const [id, preset] of presets) {
      preset.button.addEventListener("click", () => {
        draft = {};
        enqueue({
          on: true, segmentOn: true, segmentBrightness: 255,
          brightness: remembered[id], rgb: preset.rgb, white: preset.white, label: id,
        });
      });
    }

    function edit(field, value) {
      draft[field] = value;
      if (field !== "brightness") draft.label = "custom";
      render();
    }

    function commit(field) {
      if (!(field in draft)) return;
      const patch = {[field]: draft[field]};
      const label = view().label;
      delete draft[field];
      if (field === "brightness" && presets.has(label)) {
        remembered[label] = patch.brightness;
        savePreferences();
      } else if (field !== "brightness") {
        patch.label = "custom";
        if (!("rgb" in draft) && !("white" in draft)) delete draft.label;
      }
      enqueue(patch, 125);
    }

    for (const field of ["brightness", "rgb", "white"]) {
      const control = input(field);
      const read = () => field === "rgb" ? control.value : Number(control.value);
      control.addEventListener("input", () => edit(field, read()));
      control.addEventListener("change", () => {
        if (!(field in draft)) edit(field, read());
        commit(field);
      });
      control.addEventListener("blur", () => commit(field));
    }

    light.addEventListener("submit", event => {
      event.preventDefault();
      if (event.submitter === power) {
        const turningOn = !on(view());
        enqueue(turningOn ? {on: true, segmentOn: true} : {on: false});
      } else {
        for (const field of ["brightness", "rgb", "white"]) commit(field);
      }
    });

    async function refresh() {
      if (document.hidden || polling || sent) return;
      polling = true;
      const started = revision;
      try {
        const data = await jsonRequest("/json");
        if (sent || started !== revision) return;
        accept(data.state);
        if (error === "connection") {
          error = undefined;
          announce("");
        } else if (error === "write") {
          error = "write-reconciled";
          announce("The change could not be confirmed. Showing the controller’s current state.", true);
        }
      } catch {
        if (sent || started !== revision) return;
        if (error !== "write") error = "connection";
        announce("Controller unavailable. Showing the last known state.", true);
      } finally {
        polling = false;
      }
    }

    fine.open = !window.matchMedia("(max-width: 639px)").matches;
    light.querySelector("[data-presets]").hidden = false;
    light.querySelector("[data-apply]").hidden = true;
    render();
    return refresh;
  }

  const refresh = light ? setupDashboard() : async () => {
    if (document.hidden || !uptime) return;
    try {
      updateUptime((await jsonRequest("/json/info")).uptime);
    } catch {
      // Preserve the last known uptime while reconnecting.
    }
  };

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
          method: "POST", body: new URLSearchParams(new FormData(form)),
        });
        const page = new DOMParser().parseFromString(await response.text(), "text/html");
        const message = page.querySelector("[role=status]:not([hidden]), main .compact h1");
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
