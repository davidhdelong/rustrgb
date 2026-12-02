"use strict";

const $ = id => document.getElementById(id);
const selected = new Map();
let config, working, entries = [], jobs = [], status = {};
let capabilities;
let folder = {root: 0, path: ""}, browseRevision = 0;
let writeSettings = Promise.resolve();
let previewRevision = 0;

function element(tag, value, cls) {
    const node = document.createElement(tag);
    if (value != null) node.textContent = value;
    if (cls) node.className = cls;
    return node;
}

function button(label, action, cls) {
    const node = element("button", label, cls);
    node.type = "button";
    node.addEventListener("click", () => run(action));
    return node;
}

function notice(message = "", error = false) {
    $("notice").hidden = !message;
    $("notice").textContent = message;
    $("notice").classList.toggle("error", error);
}

async function run(action) {
    try { await action(); }
    catch (error) { notice(error.message, true); }
}

class ConnectionError extends Error {}

const disconnected = new Set();
function showConnection(source, failed) {
    if (failed) disconnected.add(source);
    else disconnected.delete(source);
    const banner = $("connection");
    banner.hidden = disconnected.size === 0;
    banner.textContent = banner.hidden ? "" : "Cinema Sync is temporarily unreachable. Reconnecting…";
}

async function api(path, body) {
    let result;
    try {
        result = await fetch("/api/" + path, body === undefined ? {} : {
            method: "POST", headers: {"Content-Type": "application/json"}, body: JSON.stringify(body)
        });
    } catch (error) {
        throw new ConnectionError("Cinema Sync is temporarily unreachable.", {cause: error});
    }
    const data = await result.json().catch(() => null);
    if (!result.ok) throw new Error(data?.error || result.statusText || "Request failed");
    return data;
}

const name = value => (value || "").split(/[\\/]/).pop();
const label = value => (value || "").replaceAll("_", " ").replace(/^./, c => c.toUpperCase());
const when = seconds => {
    const n = Math.max(0, Math.floor(seconds || 0));
    const m = Math.floor(n / 60) % 60, s = n % 60;
    return (n >= 3600 ? Math.floor(n / 3600) + ":" + String(m).padStart(2, "0") : m) + ":" + String(s).padStart(2, "0");
};
const bytes = n => n >= 1048576 ? (n / 1048576).toFixed(1) + " MiB" : n >= 1024 ? (n / 1024).toFixed(1) + " KiB" : n + " B";
const badge = state => element("span", label(state), "status " + state);
const key = item => item.root + ":" + item.path;
const playing = (action, args = {}) => api("playing", {action, ...args});
const fileEntries = () => entries.filter(entry => !entry.directory);

document.querySelectorAll("[data-view]").forEach(tab => tab.addEventListener("click", () => {
    document.querySelectorAll("[data-view]").forEach(candidate => {
        const active = candidate === tab;
        $(candidate.dataset.view).hidden = !active;
        if (active) candidate.setAttribute("aria-current", "page");
        else candidate.removeAttribute("aria-current");
    });
    notice();
    if (tab.dataset.view === "tracks") run(refreshTracks);
}));

let savedTracks = [], trackRequest = 0;

async function refreshTracks() {
    const request = ++trackRequest;
    const tracks = await api("tracks");
    if (request !== trackRequest) return;
    savedTracks = tracks;
    renderTracks();
}

function renderTracks() {
    const search = $("track-search").value.trim().toLowerCase();
    const results = savedTracks.filter(track => track.filename.toLowerCase().includes(search));
    const summary = results.length + (results.length === 1 ? " track" : " tracks");
    $("track-summary").textContent = summary + (search ? " matching" : "") + " · " +
        bytes(results.reduce((total, track) => total + track.status.bytes, 0));
    const panel = $("track-library");
    panel.replaceChildren();
    if (!results.length) {
        panel.append(element("p", search ? "No matching tracks." : "Generate a lighting track from the Movies tab.", "muted"));
        return;
    }
    const rows = element("div", null, "rows");
    for (const track of results) {
        const row = element("div", null, "row track-row");
        const title = element("div", null, "file");
        const [frames, seconds] = track.fps;
        const details = [seconds ? (frames / seconds).toFixed(2).replace(/\.00$/, "") + " fps" : "", when(track.duration),
            bytes(track.status.bytes), track.status.generated_at ? new Date(track.status.generated_at * 1000).toLocaleString() : ""];
        title.append(element("p", track.filename), element("small", details.filter(Boolean).join(" · ")),
            element("small", track.source, "track-path"));
        const actions = element("div", null, "toolbar");
        if (track.selection) {
            if (track.status.state === "ready") {
                actions.append(button("Play", () => playing("start", {selection: track.selection})));
            }
            actions.append(button("Regenerate", () => {
                if (confirm("Replace the saved track for " + track.filename + " using the current generation settings?")) {
                    return generate([track.selection]);
                }
            }));
        }
        actions.append(button("Delete", async () => {
            if (!confirm("Delete the saved lighting track for " + track.filename + "?")) return;
            await api("tracks/" + track.id + "/delete", {});
            await refreshTracks();
            notice("Lighting track deleted.");
        }));
        row.append(title, badge(track.status.state), actions);
        rows.append(row);
    }
    panel.append(rows);
}

$("track-search").oninput = renderTracks;
$("track-refresh").onclick = () => run(refreshTracks);

function fillRoots() {
    $("root").replaceChildren();
    config.movie_dirs.forEach((path, index) => $("root").append(new Option(path, index)));
    if (folder.root >= config.movie_dirs.length) folder = {root: 0, path: ""};
    if (!config.movie_dirs.length) $("root").append(new Option("Add a directory in Settings", ""));
    $("root").value = config.movie_dirs.length ? String(folder.root) : "";
    $("root").disabled = !config.movie_dirs.length;
}

async function browse(reset = false) {
    const revision = ++browseRevision;
    if (reset) $("search").value = "";
    const rows = config.movie_dirs.length ? await api("browse", {...folder, search: $("search").value}) : [];
    if (revision !== browseRevision) return;
    entries = rows;
    const crumb = $("breadcrumbs");
    crumb.replaceChildren();
    if (config.movie_dirs.length) {
        crumb.append(button(config.movie_dirs[folder.root], () => navigate("")));
        const parts = folder.path.split(/[\\/]/).filter(Boolean);
        parts.forEach((part, index) => crumb.append(element("span", "›"),
            button(part, () => navigate(parts.slice(0, index + 1).join("/")))));
    }
    renderRows();
}

function navigate(path) {
    folder.path = path;
    return browse(true);
}

function jobFor(entry) {
    return jobs.findLast(job => job.movie === entry.absolute);
}

function renderRows() {
    const panel = $("browser");
    panel.replaceChildren();
    showSelection();
    if (!entries.length) {
        panel.append(element("p", config.movie_dirs.length ? "No matching files in this folder." : "Add a movie directory in Settings to get started.", "muted"));
        return;
    }
    const rows = element("div", null, "rows");
    for (const entry of entries) {
        const row = element("div", null, "row");
        const title = element("div", null, "file");
        if (entry.directory) {
            row.append(element("span", "↳", "muted"), button(entry.name, () => navigate(entry.selection.path), "folder"));
        } else {
            const input = element("input");
            const id = key(entry.selection);
            input.type = "checkbox";
            input.checked = selected.has(id);
            input.setAttribute("aria-label", "Select " + entry.name);
            input.onchange = () => {
                if (input.checked) selected.set(id, entry.selection);
                else selected.delete(id);
                showSelection();
            };
            title.append(element("p", entry.name), element("small", bytes(entry.bytes) + (entry.track.bytes ? " · Track " + bytes(entry.track.bytes) : "")));
            const job = jobFor(entry);
            const trackState = job && ["queued", "processing", "failed"].includes(job.state) ? job.state : entry.track.state;
            const actions = element("div", null, "toolbar");
            actions.append(button("Details", () => inspect(entry, false)), button("Preview", () => inspect(entry, true)));
            if (entry.track.state === "ready") actions.append(button("Play", () => playing("start", {selection: entry.selection})));
            if (!["queued", "processing"].includes(trackState)) {
                actions.append(button(entry.track.bytes ? "Regenerate" : "Generate", () => generate([entry.selection])));
                if (entry.track.bytes) actions.append(button("Delete", async () => {
                    if (!confirm("Delete the lighting track for " + entry.name + "?")) return;
                    await api("track/delete", entry.selection);
                    await browse();
                }));
            }
            row.append(input, title, badge(trackState), actions);
        }
        rows.append(row);
    }
    panel.append(rows);
}

function showSelection() {
    const files = fileEntries();
    const count = files.filter(entry => selected.has(key(entry.selection))).length;
    $("generate-selected").disabled = !selected.size;
    $("select-folder").hidden = !files.length;
    $("select-all").checked = files.length > 0 && count === files.length;
    $("select-all").indeterminate = count > 0 && count !== files.length;
}
$("select-all").onchange = () => {
    const checked = $("select-all").checked;
    for (const {selection} of fileEntries()) {
        if (checked) selected.set(key(selection), selection);
        else selected.delete(key(selection));
    }
    renderRows();
};

async function generate(files, settings) {
    const ids = await api("jobs", {files, settings});
    notice(ids.length ? "Queued " + ids.length + (ids.length === 1 ? " track." : " tracks.") : "The selected tracks are already queued.");
    await refreshJobs();
}

$("root").onchange = () => run(() => {
    selected.clear();
    folder = {root: Number($("root").value), path: ""};
    return browse(true);
});
let searchTimer;
$("search").oninput = () => {
    clearTimeout(searchTimer);
    searchTimer = setTimeout(() => run(() => browse()), 180);
};
$("generate-selected").onclick = () => run(async () => {
    await generate([...selected.values()]);
    selected.clear();
    renderRows();
});

function timerText(progress) {
    if (!progress) return "";
    const left = progress.remaining_seconds;
    return [label(progress.stage), progress.backend, Math.round(progress.percent) + "%",
        progress.speed ? progress.speed.toFixed(2) + "× real time" : "", left == null ? "" : when(left) + " remaining",
        when(progress.elapsed_seconds) + " elapsed"].filter(Boolean).join(" · ");
}

let jobSignature = "";
async function refreshJobs() {
    jobs = await api("jobs");
    const signature = JSON.stringify(jobs.map(job => [job.id, job.state]));
    if (jobSignature !== signature) {
        jobSignature = signature;
        if (config) await run(browse);
        if (!$("tracks").hidden) await refreshTracks();
    }
    if ($("jobs").contains(document.activeElement)) return;
    const panel = $("jobs");
    if (!jobs.length) { panel.replaceChildren(element("p", "No tracks in the processing queue.", "muted")); return; }
    const rows = element("div", null, "rows");
    const rank = {processing: 0, queued: 1, failed: 2, canceled: 3, completed: 4};
    for (const job of jobs.toSorted((a, b) => rank[a.state] - rank[b.state] || b.id - a.id)) {
        const row = element("div", null, "job");
        const state = element("div", null, "state-block");
        state.append(element("p", name(job.movie)), badge(job.state));
        if (job.progress) {
            const bar = element("progress");
            bar.max = 100;
            bar.value = job.progress.percent;
            bar.setAttribute("aria-label", "Processing " + name(job.movie));
            state.append(bar, element("p", timerText(job.progress), "muted"));
        }
        if (job.error) state.append(element("p", job.error, "error"));
        const action = element("div", null, "toolbar");
        if (["queued", "processing"].includes(job.state)) action.append(button("Cancel", async () => {
            await api("jobs/" + job.id + "/cancel", {}); document.activeElement.blur(); await refreshJobs();
        }));
        if (["failed", "canceled"].includes(job.state)) action.append(button("Retry", async () => {
            await api("jobs/" + job.id + "/retry", {}); document.activeElement.blur(); await refreshJobs();
        }));
        row.append(state, action); rows.append(row);
    }
    panel.replaceChildren(rows);
}

const processingFields = [
    ["fps", "Lighting frames per second", [10,15,20,24,25,30,60]],
    ["width", "Analysis width", [64,960,1]], ["height", "Analysis height", [36,540,1]],
    ["zones", "Top, right, bottom, left zones", "integer-list"],
    ["black_bars", "Black-bar detection", ["adaptive","fixed","manual","disabled"]],
    ["black_threshold", "Black threshold (8-bit)", [2,48,1]],
    ["manual_crop", "Manual crop (left, top, right, bottom fractions)", "number-list"],
    ["sample_depth", "Sampling band (fraction)", [.02,.30,.01]],
    ["spatial_smoothing", "Spatial smoothing", [0,1,.01]],
    ["temporal_smoothing", "Temporal smoothing", [0,.98,.01]],
    ["tone", "HDR tone mapping", ["auto","bt2390","mobius","hable","reinhard"]],
    ["target_nits", "Software target luminance (nits)", [40,300,1]],
    ["exposure", "Software HDR exposure (stops)", [-3,3,.1]],
    ["desaturation", "Software HDR highlight desaturation", [0,10,.1]],
    ["saturation", "Color saturation", [0,2,.01]]
];
const groups = [
    ["Plex", "plex", [
        ["url","Server URL"],["token","API token (blank keeps stored token)","password"],["client","Target playback device ID"],
        ["idle_poll_seconds","Idle polling interval (seconds)",[1,60,.5]],
        ["mappings","Filesystem path mappings (Plex prefix => local folder)","mappings"]
    ]],
    ["RustRGB controller","controller",[
        ["host","Controller IP or hostname"],["manual","Use configured UDP port without HTTP discovery","checkbox"],
        ["port","UDP port",[1,65535,1]],["edges","Top, right, bottom, left LED counts","integer-list"],
        ["start_corner","Start corner",{0:"Top left",1:"Top right",2:"Bottom right",3:"Bottom left"}],
        ["start_offset","Start offset (LEDs)",[0,386,1]],["clockwise","Clockwise wiring","checkbox"],
        ["bottom_gap","Centered bottom gap (fraction)",[0,.90,.01]],["blend_corners","Blend corners","checkbox"]
    ]],
    ["Media",null,[
        ["movie_dirs","Movie directories (one per line)","lines"],["track_dir","Track directory"],["listen","Listen address (restart required)"],
        ["concurrency","Concurrent processing jobs",[1,8,1]],["ffmpeg","FFmpeg executable"],["ffprobe","FFprobe executable"],
        ["acceleration","Decode acceleration",["auto","software","qsv","vaapi"]],["threads","FFmpeg thread limit",[1,32,1]]
    ]],
    ["Lighting generation","processing",processingFields]
];

function fields(parent, model, descriptors) {
    for (const [key, title, type] of descriptors) {
        const field = element("label", title, "field"), value = model[key];
        let input, read;
        if (["lines","mappings"].includes(type)) {
            input = element("textarea");
            input.value = type === "lines" ? value.join("\n") : value.map(item => item.plex + " => " + item.local).join("\n");
            const lines = () => input.value.split("\n").map(s => s.trim()).filter(Boolean);
            read = type === "lines" ? lines : () => lines().map(line => {
                const [plex, local] = line.split("=>").map(part => part.trim());
                if (!plex || !local) throw new Error("Each Plex path mapping needs a source prefix and local folder.");
                return {plex,local};
            });
        } else if ((Array.isArray(type) && (typeof type[0] === "string" || type.length !== 3)) || (type && !Array.isArray(type) && typeof type === "object")) {
            input = element("select");
            if (Array.isArray(type)) type.forEach(option => {
                const text = {"bt2390":"BT.2390","mobius":"Mobius","sdr":"SDR"}[option] || label(String(option));
                const entry = new Option(text,option);
                if (key === "tone" && capabilities) {
                    entry.hidden = option !== value && option !== "auto" && !(option === "bt2390" ? capabilities.placebo : capabilities.tonemap);
                }
                input.append(entry);
            });
            else for (const [id, title] of Object.entries(type)) input.append(new Option(title,id));
            input.value = value;
            read = () => typeof value === "number" ? Number(input.value) : input.value;
        } else {
            input = element("input");
            if (Array.isArray(type)) {
                input.type = "number";
                [input.min,input.max,input.step] = type;
            } else input.type = type === "checkbox" || type === "password" ? type : "text";
            input.value = Array.isArray(value) ? value.join(", ") : value;
            if (input.type === "checkbox") input.checked = value;
            if (input.type === "password") input.autocomplete = "off";
            read = () => {
                if (input.type === "checkbox") return input.checked;
                if (input.type === "number") return input.valueAsNumber;
                if (Array.isArray(value)) {
                    const items = input.value.split(",").map(s => s.trim());
                    const result = items.map(Number);
                    if (result.length !== 4 || items.some(s => !s) ||
                        !result.every(type === "integer-list" ? Number.isInteger : Number.isFinite)) {
                        throw new Error(title + " requires four comma-separated numbers.");
                    }
                    return result;
                }
                return input.value.trim();
            };
        }
        input.dataset.field = key;
        field.append(input);
        parent.append(field);
        parent.addEventListener("sync-fields", () => {
            try { model[key] = read(); } catch (error) { parent.fieldError ??= error; }
        });
    }
    const mapper = parent.querySelector('[data-field="tone"]');
    function updateToneFields() {
        if (!mapper) return;
        for (const field of ["target_nits","exposure","desaturation"]) {
            const control = parent.querySelector('[data-field="' + field + '"]');
            const supported = mapper.value !== "bt2390" && capabilities?.tonemap !== false &&
                (field !== "exposure" || capabilities?.exposure !== false);
            control.parentElement.hidden = !supported;
        }
    }
    mapper?.addEventListener("change",updateToneFields);
    updateToneFields();
}
function readForm(form) {
    for (const node of form.querySelectorAll(".settings-grid")) {
        node.fieldError = null;
        node.dispatchEvent(new Event("sync-fields"));
        if (node.fieldError) throw node.fieldError;
    }
}

function renderConfig() {
    working = structuredClone(config);
    const form = $("config-form");
    form.replaceChildren();
    for (const [title,key,descriptors] of groups) {
        const group = element("fieldset"), grid = element("div",null,"settings-grid");
        group.append(element("legend",title),grid);
        fields(grid,key ? working[key] : working,descriptors);
        const toolbar = element("div",null,"toolbar"), feedback = element("p",null,"muted");
        feedback.setAttribute("role","status");
        if (key === "plex") {
            const devices = element("select");
            devices.setAttribute("aria-label","Discovered Plex playback devices");
            devices.hidden = true;
            devices.onchange = () => { grid.querySelector('[data-field="client"]').value = devices.value; };
            toolbar.append(button("Test Plex and find devices",async () => {
                readForm(form);
                const found = await api("plex/clients",working.plex);
                devices.replaceChildren(new Option("Select a playback device",""));
                for (const device of found) devices.append(new Option(device.name,device.id));
                devices.value = working.plex.client;
                devices.hidden = !found.length;
                feedback.textContent = found.length ? "Plex connected. Select a device and save." : "Plex connected. Play something on your device to let the server see it.";
            }),devices);
            group.append(element("p","Webhook " + location.origin + "/api/plex/webhook","muted"));
        }
        if (key === "controller") {
            const count = element("output");
            const showCount = () => {
                const raw = grid.querySelector('[data-field="edges"]').value;
                const values = raw.split(",").map(part => Number(part.trim()));
                count.value = values.length === 4 && values.every(value => Number.isInteger(value) && value >= 0)
                    ? "Total " + values.reduce((sum, value) => sum + value, 0) + " LEDs" : "";
            };
            grid.querySelector('[data-field="edges"]').addEventListener("input",showCount);
            showCount();
            group.append(count);
            const pattern = element("select");
            pattern.setAttribute("aria-label","Orientation test pattern");
            for (const item of ["edges","top","right","bottom","left","moving","red","green","blue","white","full"]) pattern.append(new Option(label(item),item));
            toolbar.append(button("Test connection",async () => {
                readForm(form);
                const device = await api("controller/test",working.controller);
                feedback.textContent = [device.host,device.led_count + " LEDs",
                    device.powered === false ? "Power off" : "",device.capture_enabled ? "Capture enabled" : "Enable capture on the controller",
                    device.capture_active ? "Another capture stream is active" : ""].filter(Boolean).join(" · ");
            }),pattern,button("Play pattern",() => playing("test",{pattern:pattern.value})));
        }
        if (key === "processing") group.append(element("p","The controls marked Software apply to the software HDR tone mapper. Preview the selected settings before regenerating.","muted"));
        if (toolbar.childNodes.length) group.append(toolbar,feedback);
        form.append(group);
    }
    const save = element("button","Save settings","primary");
    save.type = "submit";
    form.append(save);
    form.onsubmit = event => {
        event.preventDefault();
        run(async () => {
            readForm(form);
            const next = {...working,plex:{...working.plex,automatic:config.plex.automatic},intensity:config.intensity,offset_ms:config.offset_ms};
            const rootsChanged = JSON.stringify(config.movie_dirs) !== JSON.stringify(next.movie_dirs);
            const result = await saveConfig(next);
            if (rootsChanged) {selected.clear(); folder = {root:0,path:""};}
            fillRoots();
            renderConfig();
            await browse();
            notice(result.restart_listener ? "Settings saved. Restart Cinema Sync to change its listening address." : "Settings saved.");
        });
    };
}
function saveConfig(next) {
    const saved = writeSettings.catch(() => {}).then(async () => {
        const data = await api("config",next);
        config = {...next,plex:{...next.plex,token:""}};
        return data;
    });
    writeSettings = saved;
    return saved;
}

function offset(value) {
    return value > 0 ? "+" + value + " ms ahead" : value < 0 ? Math.abs(value) + " ms behind" : "0 ms";
}
function showModifiers() {
    $("auto").checked = config.plex.automatic;
    $("intensity").value = Math.round(config.intensity * 100);
    $("offset").value = config.offset_ms;
    $("intensity-value").value = $("intensity").value + "%";
    $("offset-value").value = offset(Number($("offset").value));
}
function changeModifier(update) {
    return run(async () => {
        await writeSettings.catch(() => {});
        try { await saveConfig(update(config)); }
        finally { showModifiers(); }
    });
}
$("auto").onchange = () => {
    const automatic = $("auto").checked;
    changeModifier(previous => ({...previous,plex:{...previous.plex,automatic}}));
};
$("intensity").oninput = () => $("intensity-value").value = $("intensity").value + "%";
$("offset").oninput = () => $("offset-value").value = offset(Number($("offset").value));
$("intensity").onchange = () => {
    const intensity = Number($("intensity").value) / 100;
    changeModifier(previous => ({...previous,intensity}));
};
$("offset").onchange = () => {
    const offset_ms = Number($("offset").value);
    changeModifier(previous => ({...previous,offset_ms}));
};

const encode = n => Math.round(255 * (n / 255 <= .00313 ? n / 255 * 12.92 : 1.055 * (n / 255) ** (1 / 2.4) - .055));
const rgb = (array,i) => "rgb(" + [encode(array[i*3]),encode(array[i*3+1]),encode(array[i*3+2])].join(",") + ")";
function drawPerimeter(canvas,colors,edges,setup) {
    const context=canvas.getContext("2d");
    const w=canvas.width,h=canvas.height;
    context.fillStyle="#171818"; context.fillRect(0,0,w,h);
    context.fillStyle="#252628"; context.fillRect(15,15,w-30,h-30);
    if (!colors?.length) return;
    const total = edges.reduce((sum,n) => sum+n,0);
    if (colors.length !== total*3) return;
    let physical = 0;
    const spans = [
        [19,6,w-38,7],[w-13,19,h-38,7],
        [w-19,h-13,w-38,7],[6,h-19,h-38,7]
    ];
    for (let step=0;step<4;step++) {
        let edge=step;
        if (setup) edge=(setup.start_corner+(setup.clockwise ? step : 3-step))%4;
        const [x,y,length,t]=spans[edge], n=edges[edge];
        for (let a=0;a<n;a++,physical++) {
            const slot=setup && !setup.clockwise ? n-1-a : a;
            const index=setup ? (physical+total-setup.start_offset)%total : physical;
            const delta=length/n;
            let along=slot/n*length;
            if (edge===2 && setup?.bottom_gap && n>=2) {
                const half = Math.floor(n/2);
                const available = length*(1-setup.bottom_gap)/2;
                along=slot<half ? available*slot/half : length-available+available*(slot-half)/(n-half);
            }
            context.fillStyle=rgb(colors,index);
            if (edge===0) context.fillRect(x+along,y,Math.max(1,delta),t);
            if (edge===1) context.fillRect(x,y+along,t,Math.max(1,delta));
            if (edge===2) context.fillRect(x-along-delta,y,Math.max(1,delta),t);
            if (edge===3) context.fillRect(x,y-along-delta,t,Math.max(1,delta));
        }
    }
}

let lastPlaying, seeking=false;
$("seek").oninput = () => {seeking=true;$("elapsed").textContent = when($("seek").value);};
$("seek").onchange = () => run(async () => {
    try {await playing("seek",{seconds:Number($("seek").value)});}
    finally {seeking=false; lastPlaying=null;}
});
$("seek").onblur = () => {seeking=false;};
$("pause").onclick = () => run(() => playing(status.state === "paused" ? "resume" : "pause"));
$("stop").onclick = () => run(() => playing("stop"));
async function refreshPlaying() {
    status = await api("playing");
    const signature=JSON.stringify(status);
    if (lastPlaying===signature) return;
    lastPlaying=signature;
    $("movie-title").textContent=status.title || "Idle";
    $("play-state").textContent=label(status.state);
    $("play-state").className="status " + status.state;
    $("play-info").textContent=[status.filename===status.title?"":status.filename,status.device,status.hdr,
        status.aspect ? status.aspect.toFixed(2) + ":1" : "",
        status.streaming ? status.fps.toFixed(0) + (status.live ? " fps · Live processing" : " fps · Streaming") : status.live ? "Waiting for live lighting" : status.title ? (status.available ? "Track ready" : "Lighting stream inactive") : "",
        status.owner==="plex" && status.streaming ? Math.round(status.drift_ms) + " ms Plex drift" + (status.fire_tv_timing ? " · Fire TV timing" : "") : "",
        status.streaming ? offset(status.offset_ms) : ""].filter(Boolean).join(" · ");
    if (!seeking) {
        $("seek").max=status.duration || 1;
        $("seek").value=status.seconds || 0;
        $("elapsed").textContent=when(status.seconds);
    }
    $("duration").textContent=when(status.duration);
    $("seek").disabled=!(status.owner==="manual" && status.streaming);
    $("pause").disabled=$("seek").disabled;
    $("pause").textContent=status.state==="paused"?"Resume":"Pause";
    $("stop").disabled=!status.streaming;
    $("play-error").hidden=!status.error;
    $("play-error").textContent=status.error || "";
    drawPerimeter($("live-colors"),status.colors,config.controller.edges,config.controller);
}

function frame(canvas,w,h,pixels) {
    canvas.width=w; canvas.height=h;
    const ctx=canvas.getContext("2d");
    const data=ctx.createImageData(w,h);
    for (let i=0,j=0;i<pixels.length;i+=3,j+=4) {
        data.data[j]=pixels[i]; data.data[j+1]=pixels[i+1]; data.data[j+2]=pixels[i+2]; data.data[j+3]=255;
    }
    ctx.putImageData(data,0,0);
    return ctx;
}
function drawCrop(ctx,result) {
    const {width:w,height:h,crop,sample_depth:depth,zones,colors}=result;
    const {left:x,top:y,right,bottom}=crop;
    const ww=right-x,hh=bottom-y;
    ctx.fillStyle="rgba(0,0,0,.57)";
    ctx.fillRect(0,0,w,y);ctx.fillRect(0,bottom,w,h-bottom);ctx.fillRect(0,y,x,hh);ctx.fillRect(right,y,w-right,hh);
    const dx=ww*depth, dy=hh*depth;
    const sides=[[x,y,ww,dy],[right-dx,y,dx,hh],[right,bottom-dy,ww,dy],[x,bottom,dx,hh]];
    let index=0;
    for (const [edge,n] of zones.entries()) {
        const [sx,sy,sw,sh]=sides[edge];
        for (let i=0;i<n;i++,index++) {
            const rect = [
                [sx+i*sw/n,sy,sw/n,sh],[sx,sy+i*sh/n,sw,sh/n],
                [sx-(i+1)*sw/n,sy,sw/n,sh],[sx,sy-(i+1)*sh/n,sw,sh/n]
            ][edge];
            ctx.fillStyle=rgb(colors,index);
            ctx.globalAlpha=.65;
            ctx.fillRect(...rect);
            ctx.globalAlpha=1; ctx.strokeStyle="#ffffffa0"; ctx.lineWidth=.65; ctx.strokeRect(...rect);
        }
    }
    ctx.strokeStyle="#85ebef"; ctx.lineWidth=1;
    ctx.strokeRect(x+.5,y+.5,Math.max(0,ww-1),Math.max(0,hh-1));
}

async function inspect(entry, openPreview) {
    const dialog=$("inspector"), content=$("inspector-content");
    const revision=++previewRevision;
    $("inspector-title").textContent=entry.name;
    content.replaceChildren(element("p","Reading movie metadata…","muted"));
    dialog.showModal();
    let detail;
    try {detail=await api("movie",entry.selection);}
    catch(error) {if (revision===previewRevision) content.replaceChildren(element("p",error.message,"error"));return;}
    if (!dialog.open || revision!==previewRevision) return;
    const {info,track}=detail;
    const list=element("dl");
    const values = [
        ["Video",info.width+" × "+info.height+" · "+info.codec+" · "+info.depth+"-bit"],["Duration",when(info.duration)],
        ["HDR",info.hdr + (info.dolby_profile ? " Profile " + info.dolby_profile : "")],
        ["Color", [info.primaries,info.transfer,info.matrix,info.range].filter(Boolean).join(" · ")],
        ["Lighting track",label(track.state)+(track.bytes?" · "+bytes(track.bytes):"")]
    ];
    if (track.generated_at) values.push(["Generated",new Date(track.generated_at*1000).toLocaleString()]);
    if (info.max_cll != null || info.max_fall != null) values.push(["Content light",String(info.max_cll ?? "—") + " / " + String(info.max_fall ?? "—") + " nits"]);
    for (const [title,value] of values) list.append(element("dt",title),element("dd",value));
    const settings = structuredClone(config.processing), details=element("details"), form=element("form");
    details.open=openPreview;
    const adjust=element("details"), grid=element("div",null,"settings-grid");
    fields(grid,settings,processingFields);
    adjust.append(element("summary","Adjust generation settings"),grid);
    const position=element("input"), time=element("output",when(info.duration/2));
    position.type="range"; position.step=.01; position.min=0; position.max=info.duration; position.value=info.duration/2;
    position.setAttribute("aria-label","Movie preview position");
    position.oninput=()=>time.value=when(position.value);
    const timeRow=element("label","Preview position","timeline");timeRow.append(position,time);
    const images=element("div",null,"previews");
    const canvases=["Original source (browser approximation)","Processed with active picture and sampling zones","Extracted zone colors"].map(title => {
        const box=element("div"); const canvas=element("canvas",null,"preview-image");
        canvas.width=320; canvas.height=180;
        canvas.setAttribute("role","img");canvas.setAttribute("aria-label",title);
        box.append(element("h3",title),canvas);images.append(box);return canvas;
    });
    images.hidden=true;
    const feedback=element("p",null,"muted"); feedback.setAttribute("role","status");
    const toolbar=element("div",null,"toolbar");
    const render=element("button","Preview frame","primary");render.type="submit";
    let request=0;
    form.onsubmit=async event=>{
        event.preventDefault();
        const current=++request;
        feedback.className="muted";
        feedback.textContent="Rendering preview…";
        try {
            readForm(form);
            const data=await api("preview",{selection:entry.selection,seconds:Number(position.value),settings});
            if (current!==request || revision!==previewRevision || !dialog.open) return;
            images.hidden=false;
            frame(canvases[0],data.width,data.height,data.original);
            drawCrop(frame(canvases[1],data.width,data.height,data.processed),data);
            drawPerimeter(canvases[2],data.colors,data.zones);
            feedback.textContent=[data.hdr,data.tone,data.backend,
                "Active picture "+(data.crop.right-data.crop.left)+" × "+(data.crop.bottom-data.crop.top),
                data.aspect.toFixed(2)+":1","Crop confidence "+Math.round(data.confidence*100)+"%",data.note].filter(Boolean).join(" · ");
        } catch(error) {
            if (current!==request || revision!==previewRevision) return;
            feedback.className="error"; feedback.textContent=error.message;
        }
    };
    toolbar.append(render,button("Generate with these settings",async()=>{
        readForm(form); await generate([entry.selection],settings); dialog.close();
    }));
    form.append(timeRow,adjust,toolbar,feedback,images);
    details.append(element("summary","Black-bar and tone-mapping preview"),form);
    content.replaceChildren(list,details);
    if (openPreview) form.requestSubmit();
}
$("inspector").addEventListener("close",()=>{previewRevision++;});

async function start() {
    while (!config) {
        try {
            config = await api("config");
            showConnection(start, false);
        } catch (error) {
            if (!(error instanceof ConnectionError)) throw error;
            showConnection(start, true);
            await new Promise(resolve => setTimeout(resolve, 1500));
        }
    }
    fillRoots();
    showModifiers();
    renderConfig();
    await run(browse);
    api("features").then(features => {
        capabilities = features;
        if ($("settings").hidden) renderConfig();
        const available=Object.entries(features).filter(([,enabled])=>enabled).map(([mode])=>mode);
        $("features").textContent=available.length ? "Compiled FFmpeg features · "+available.join(" · ") : "No optional FFmpeg features detected.";
    }).catch(error=>$("features").textContent=error.message);
    async function poll(task, delay) {
        let next = delay;
        try {
            await task();
            showConnection(task, false);
        } catch (error) {
            const failed = error instanceof ConnectionError;
            showConnection(task, failed);
            if (!failed) notice(error.message, true);
            next = Math.max(delay, 1500);
        }
        setTimeout(() => poll(task, delay), next);
    }
    poll(refreshJobs, 1200);
    poll(refreshPlaying, 250);
}
run(start);
