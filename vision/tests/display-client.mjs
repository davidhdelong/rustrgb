// Run with Node.js 22+ and a compiled Vision binary.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { createConnection } from "node:net";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

const binary = process.argv[2] ?? "vision/target/debug/rustrgb-vision";
const directory = await mkdtemp(join(tmpdir(), "vision-display-"));
const config = join(directory, "vision.json");
const key = "simulation-admin-key-for-pairing-tests";
await writeFile(config, JSON.stringify({
  version:1, web_bind:"127.0.0.1", web_port:0,
  camera:{backend:"synthetic",size:[320,240],fps:30},
}));
const service = spawn(binary, ["--config", config], {
  env:{...process.env, RUSTRGB_VISION_CALIBRATION_KEY:key},
  stdio:["ignore", "pipe", "inherit"],
});
const exited = new Promise(resolve => service.once("close", resolve));
let display;
try {
  const base = await new Promise((resolve, reject) => {
    const timeout = setTimeout(() => reject(new Error("Vision startup timed out")), 5000);
    service.once("error", reject);
    service.once("exit", code => reject(new Error(`Vision exited with ${code}`)));
    let output = "";
    service.stdout.on("data", bytes => {
      output += bytes.toString();
      const match = output.match(/RustRGB Vision (http:[^\s]+)\n/);
      if (match) {
        clearTimeout(timeout);
        resolve(match[1]);
      }
    });
  });
  const endpoint = "/api/v1/calibration";
  const admin = async (path, method, payload) => fetch(base + endpoint + path, {
    method,
    headers:{Authorization:`Bearer ${key}`,"Content-Type":"application/json"},
    body:payload === undefined ? undefined : JSON.stringify(payload),
  });
  const unauthorized = await fetch(base + endpoint + "/display/pair", {method:"POST"});
  assert.equal(unauthorized.status, 401);
  assert.equal((await admin("/display/measurement", "POST", {settling_ms:180,frames:4})).status, 204);
  const pair = await admin("/display/pair", "POST");
  assert.equal(pair.status, 200);
  const {code} = await pair.json();
  const url = base.replace(/^http:/, "ws:") + endpoint + "/display/socket";

  function connect(code) {
    const connection = new WebSocket(url);
    const queue = [];
    connection.addEventListener("open", () => connection.send(JSON.stringify({type:"pair",code})));
    connection.addEventListener("message", event => queue.push(JSON.parse(event.data)));
    return {
      connection,
      async read(predicate) {
        for (let retry = 0; retry < 250; retry++) {
          const found = queue.findIndex(predicate);
          if (found >= 0) return queue.splice(found, 1)[0];
          await sleep(10);
        }
        throw new Error("Timed out waiting for display command");
      },
    };
  }
  display = connect(code);
  await display.read(value => value.type === "paired");
  const replay = connect(code);
  try {
    await replay.read(value => value.type === "invalid_code");
  } finally {
    replay.connection.close();
  }

  async function measure(target) {
    const issued = await admin("/pattern", "POST", target);
    assert.equal(issued.status, 200);
    const command = await issued.json();
    await display.read(value => value.command?.id === command.id);
    const resultPath = `/pattern/${command.id}/result`;
    display.connection.send(JSON.stringify({
      type:"acknowledge", id:command.id + 1, dimensions:[1920,1080], screen:[1920,1080],
    }));
    await sleep(240);
    assert.equal((await admin(resultPath, "GET")).status, 202);
    display.connection.send(JSON.stringify({
      type:"acknowledge", id:command.id, dimensions:[1920,990], screen:[1920,1080],
    }));
    await sleep(240);
    assert.equal((await admin(resultPath, "GET")).status, 202);
    const geometry = await (await admin("/display/status", "GET")).json();
    assert.equal(geometry.fills_screen, false);
    display.connection.send(JSON.stringify({
      type:"acknowledge", id:command.id, dimensions:[1920,1080], screen:[1920,1080],
    }));
    assert.equal((await admin(resultPath, "GET")).status, 202);
    for (let retry = 0; retry < 100; retry++) {
      await sleep(25);
      const result = await admin(resultPath, "GET");
      if (result.status === 202) continue;
      assert.equal(result.status, 200, await result.clone().text());
      return [command.id, await result.json()];
    }
    throw new Error("Measurement was never completed");
  }

  const [blackId] = await measure({kind:"black"});
  const [markerId, result] = await measure({kind:"marker", x:.5, y:.5});
  assert.notEqual(blackId, markerId);
  assert.ok(result.observation.strength > 0);
  const status = await admin("/display/status", "GET");
  assert.deepEqual((await status.json()).dimensions, [1920,1080]);
  let newestId = markerId;
  for (const target of [{kind:"boundary"}, {kind:"checkerboard"}, {kind:"ramp"},
    {kind:"gray_code", vertical:true, bit:7, inverse:false}]) {
    [newestId] = await measure(target);
  }
  assert.equal((await admin("/pattern", "DELETE")).status, 204);
  await display.read(value => value.type === "pattern" && value.command === null);
  assert.equal((await fetch(base + endpoint + "/scan")).status, 401);
  const control = async (action, grid) => {
    const response = await admin("/scan", "POST", {action, grid});
    assert.equal(response.status, 200, await response.clone().text());
    return response.json();
  };
  const scanStatus = async () => (await admin("/scan", "GET")).json();
  assert.equal((await control("start", [3,3])).phase, "running");
  const short = await display.read(value => value.command?.target.kind === "black" && value.command.id > newestId);
  display.connection.send(JSON.stringify({
    type:"acknowledge", id:short.command.id, dimensions:[1920,960], screen:[1920,1080],
  }));
  let shortScan;
  for (let retry = 0; retry < 20; retry++) {
    shortScan = await scanStatus();
    if (shortScan.phase === "failed") break;
    await sleep(40);
  }
  assert.equal(shortScan.phase, "failed");
  assert.match(shortScan.error, /viewport/);
  const measuredMarkers = new Set();
  const acknowledge = event => {
    const message = JSON.parse(event.data);
    if (message.command?.target.kind === "marker") measuredMarkers.add(message.command.id);
    if (message.command) display.connection.send(JSON.stringify({
      type:"acknowledge", id:message.command.id, dimensions:[1920,1080], screen:[1920,1080],
    }));
  };
  display.connection.addEventListener("message", acknowledge);
  assert.equal((await control("start", [3,3])).phase, "running");
  assert.equal((await admin("/pattern", "POST", {kind:"black"})).status, 409);
  const paused = await control("pause");
  assert.equal(paused.phase, "paused");
  await sleep(400);
  assert.equal((await scanStatus()).completed, paused.completed);
  assert.equal((await control("resume")).phase, "running");
  // Only the display remains active. Vision issues all subsequent patterns.
  for (let attempt = 0; attempt < 160 && measuredMarkers.size < 9; attempt++) await sleep(50);
  assert.equal(measuredMarkers.size, 9);
  await sleep(800);
  const complete = await scanStatus();
  assert.equal(complete.phase, "complete", JSON.stringify(complete));
  assert.equal(complete.completed, 9);
  assert.equal(complete.observations.length, 9);
  assert.ok(complete.observations.some(point => point !== null));
  assert.equal((await control("restart")).completed, 0);
  assert.equal((await control("cancel")).phase, "canceled");
  const grayIds = new Set();
  const countGray = event => {
    const command = JSON.parse(event.data).command;
    if (command?.target.kind === "gray_code") grayIds.add(command.id);
  };
  display.connection.addEventListener("message", countGray);
  assert.equal((await admin("/display/measurement", "POST", {settling_ms:100,frames:2})).status, 204);
  const dimensions = [320,240];
  const grid = [33,21];
  const sin = Math.sin(55 * Math.PI / 180);
  const cos = Math.cos(55 * Math.PI / 180);
  const focal = dimensions[0] / (200 * Math.PI / 180);
  const observations = [];
  for (let y = 0; y < grid[1]; y++) {
    for (let x = 0; x < grid[0]; x++) {
      const worldX = (x / (grid[0] - 1) - .5) * 2170;
      const worldY = 65 + y / (grid[1] - 1) * 1220;
      const cameraY = worldY * cos - 152.4 * sin;
      const cameraZ = worldY * sin + 152.4 * cos;
      const radius = Math.hypot(worldX, cameraY);
      const scale = focal * Math.atan2(radius, cameraZ) / radius;
      const point = {x:159.5 + worldX * scale, y:119.5 + cameraY * scale};
      observations.push(point.x < 0 || point.x > 319 || point.y < 0 || point.y > 239 ? null : point);
    }
  }
  const profile = {
    version:1, name:"Simulated reference geometry", grid, observations,
    capture:{backend:"synthetic",device:null,size:dimensions,encoding:"linear_rgb"},
  };
  const sweep = await admin("/scan", "POST", {action:"start",profile});
  assert.equal(sweep.status, 200, await sweep.clone().text());
  for (let retry = 0; retry < 240 && grayIds.size < 32; retry++) await sleep(50);
  assert.equal(grayIds.size, 32);
  await sleep(600);
  const gray = await scanStatus();
  assert.equal(gray.phase, "complete");
  assert.equal(gray.gray_code.length, 32);
  assert.equal(new Set(gray.gray_code.map(result => result.id)).size, 32);
  for (const vertical of [false, true]) {
    for (const inverse of [false, true]) {
      const coarse = gray.gray_code.find(result => result.target.vertical === vertical
        && result.target.bit === 7 && result.target.inverse === inverse);
      assert.ok(coarse?.validation.matched, JSON.stringify(coarse));
    }
  }
  display.connection.removeEventListener("message", countGray);
  const patchIds = new Set();
  const countPatches = event => {
    const command = JSON.parse(event.data).command;
    if (command?.target.kind === "patch") patchIds.add(command.id);
  };
  display.connection.addEventListener("message", countPatches);
  const colorScan = await admin("/scan", "POST", {action:"start",profile,color:true});
  assert.equal(colorScan.status, 200, await colorScan.clone().text());
  for (let retry = 0; retry < 160 && patchIds.size < 10; retry++) await sleep(50);
  assert.equal(patchIds.size, 10);
  await sleep(600);
  const color = await scanStatus();
  assert.equal(color.phase, "complete", JSON.stringify(color));
  assert.equal(color.completed, 10);
  assert.equal(color.color.rejected.length, 0);
  assert.ok(color.color.result.regions.some(Boolean));
  display.connection.removeEventListener("message", countPatches);
  display.connection.removeEventListener("message", acknowledge);
  const disconnected = await admin("/pattern", "POST", {kind:"black"});
  const pending = await disconnected.json();
  await display.read(value => value.command?.id === pending.id);
  display.connection.close();
  for (let retry = 0; retry < 50; retry++) {
    const response = await admin("/display/status", "GET");
    if (!(await response.json()).paired) break;
    await sleep(20);
  }
  assert.equal((await admin(`/pattern/${pending.id}/result`, "GET")).status, 422);
  const replacement = await (await admin("/display/pair", "POST")).json();
  const address = new URL(url);
  const silent = createConnection({host:address.hostname, port:Number(address.port)});
  try {
    silent.write([
      `GET ${address.pathname} HTTP/1.1`, `Host: ${address.host}`, "Upgrade: websocket",
      "Connection: Upgrade", `Sec-WebSocket-Key: ${randomBytes(16).toString("base64")}`,
      "Sec-WebSocket-Version: 13", "", "",
    ].join("\r\n"));
    let response = Buffer.alloc(0);
    for await (const chunk of silent.iterator({destroyOnReturn:false})) {
      response = Buffer.concat([response, chunk]);
      if (response.includes("\r\n\r\n")) break;
    }
    assert.match(response.toString(), /^HTTP\/1\.1 101 /);
    const payload = Buffer.from(JSON.stringify({type:"pair",code:replacement.code}));
    const mask = randomBytes(4);
    assert.ok(payload.length < 126);
    for (let i = 0; i < payload.length; i++) payload[i] ^= mask[i % 4];
    silent.write(Buffer.concat([Buffer.from([0x81, 0x80 | payload.length]), mask, payload]));
    silent.resume();
    let wasPaired = false;
    let stale = false;
    for (let retry = 0; retry < 100; retry++) {
      const status = await (await admin("/display/status", "GET")).json();
      if (!status.paired && wasPaired) {
        stale = true;
        break;
      }
      wasPaired ||= status.paired;
      await sleep(90);
    }
    assert.ok(stale, "silent WebSocket remained paired past the heartbeat timeout");
  } finally {
    silent.destroy();
  }
  const video = await fetch(base + "/calibration/calibration.mp4");
  assert.equal(video.headers.get("content-type"), "video/mp4");
  assert.equal(Buffer.from(await video.arrayBuffer()).subarray(4, 8).toString(), "ftyp");
  console.log("Verified display pairing, viewport rejection, heartbeat expiry, and simulated calibration scans");
} finally {
  display?.connection.close();
  service.kill("SIGTERM");
  await exited;
  await rm(directory, {recursive:true,force:true});
}
