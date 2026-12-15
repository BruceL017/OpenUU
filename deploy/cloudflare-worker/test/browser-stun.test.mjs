import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { createStunSelector } from "../public/web/stun.js";
import { OpenUUHybridClient } from "../public/web/transport.js";

// No browser or public network. Drive the same offer and candidate events a
// browser emits, including browsers that omit RTCIceCandidate.type or .url.
const servers = [
  { provider: "a", url: "stun:a.example:3478" },
  { provider: "b", url: "stun:b.example:3478" },
  { provider: "b", url: "stun:b2.example:3478" },
  { provider: "c", url: "stun:c.example:3478" },
];
const [a, b, b2, c] = servers.map((server) => server.url);
const srflx = "candidate:1 1 UDP 123 203.0.113.23 3456 typ srflx raddr 10.0.0.1 rport 7000";

function mockNetwork(nodes) {
  let clock = 0;
  const timers = new Map();
  const peers = [];
  const connection = new EventTarget();
  const env = Object.assign(new EventTarget(), {
    performance: { now: () => clock },
    navigator: { connection },
    setTimeout(fn, delay) {
      timers.set(fn, clock + delay);
      return fn;
    },
    clearTimeout(fn) { timers.delete(fn); },
    RTCPeerConnection: class {
      constructor(config) {
        this.config = config;
        this.closed = false;
        peers.push(this);
      }
      createDataChannel() {}
      async createOffer() { return { type: "offer", sdp: "" }; }
      async setLocalDescription() { this.started = true; }
      close() { this.closed = true; }
      emit(candidate = { candidate: srflx }) { this.onicecandidate?.({ candidate }); }
    },
  });
  const selector = createStunSelector(nodes, env);
  function advance(ms) {
    clock += ms;
    for (const [fn, due] of timers) {
      if (due <= clock) fn();
    }
  }
  return { env, peers, timers, selector, advance };
}

test("native probes, browser ICE and desktop direct rules cover the same providers", () => {
  const read = (path) => readFileSync(new URL('../../../' + path, import.meta.url), "utf8");
  const configured = mockNetwork().selector.urls().map(url => url.slice(5));
  const source = read("crates/openuu-core/src/wan.rs");
  const own = source.match(/const OPENUU_STUN:\s*&str\s*=\s*"([^"]+)"/)?.[1];
  const modes = source.match(/const STUN_SERVERS\b[\s\S]*?=\s*match\b([\s\S]*?)\n};/)?.[1];
  assert.ok(own && modes, "missing native STUN configuration");
  assert.match(modes, /b"self-hosted"\s*\)\s*=>\s*&\[\s*OPENUU_STUN\s*\]/);
  const automatic = modes.match(/_\s*=>\s*&\[([\s\S]*?)\]/)?.[1];
  assert.ok(automatic, "missing default STUN provider list");
  const native = automatic.split(",").map(s => s.trim()).filter(Boolean)
    .map(entry => entry === "OPENUU_STUN" ? own : JSON.parse(entry));
  assert.deepEqual(native, configured);
  for (const path of [
    "apps/macos/Sources/OpenUUApp/Views/LinkDiagnosticsView.swift",
    "apps/windows/OpenUUApp/Shared/LinkDiagnosisEvaluator.cs",
  ]) {
    const evaluator = read(path);
    for (const server of configured) assert.ok(evaluator.includes(`"${server.split(":")[0]}"`), server);
  }
});

test("partial or failed selection retries early, and a stale pair can be invalidated", async () => {
  const { peers, selector, advance } = mockNetwork(servers);
  selector.warmup();
  await Promise.resolve();
  peers[0].emit();
  advance(700);
  advance(20_001);
  selector.warmup();
  await Promise.resolve();
  assert.equal(peers.length, 8);
  peers[7].emit();
  advance(1);
  peers[5].emit();
  assert.deepEqual(selector.urls(), [c, b]);
  selector.invalidate();
  assert.deepEqual(selector.urls(), [a, b, c]);
});

test("a fast session retains alternate ports and the fastest two responders win", async () => {
  const { peers, selector, advance } = mockNetwork();
  const urls = selector.urls();
  assert.deepEqual(urls, [
    "stun:stun.chat.bilibili.com:3478",
    "stun:stun.cloudflare.com:3478",
    "stun:stun.relay.metered.ca:80",
    "stun:stun.douyucdn.cn:18000",
    "stun:stun.sipgate.net:10000",
    "stun:openuu-relay.1kb.ren:3478",
  ]);
  selector.warmup();
  await Promise.resolve();
  advance(42);
  peers[5].emit();
  assert.deepEqual(selector.urls(), [urls[5], ...urls.slice(0, 5)]);
  advance(10);
  peers[2].emit();
  assert.deepEqual(selector.urls(), [urls[5], urls[2]]);
  assert.ok(peers.every((p) => p.closed));
});

test("srflx probes share one race and choose a measured cross-provider backup", async () => {
  const { peers, timers, selector, advance } = mockNetwork(servers);
  selector.warmup();
  selector.warmup();
  assert.deepEqual(selector.urls(), [a, b, c]); // usable immediately
  await Promise.resolve();
  assert.deepEqual(peers.map((p) => p.config.iceServers), servers.map(({ url }) => [{ urls: url }]));
  assert.ok(peers.every((p) => p.started));
  peers[0].emit({ type: "host" });
  peers[3].emit({ type: "relay" });
  advance(18);
  peers[1].emit({ type: "srflx" });
  assert.deepEqual(selector.urls(), [b, a, c]);
  advance(14);
  peers[2].emit();
  assert.deepEqual(selector.urls(), [b, a, c]); // same provider cannot be the backup
  peers[0].emit(null);
  assert.deepEqual(selector.urls(), [b, c, a]);
  advance(12);
  peers[3].emit();
  assert.deepEqual(selector.urls(), [b, c]);
  assert.ok(peers.every((p) => p.closed));
  assert.equal(timers.size, 0);
  selector.warmup();
  assert.equal(peers.length, 4);
  advance(4 * 60_000);
  selector.warmup();
  assert.equal(peers.length, 8);
  advance(1000);
  assert.ok(peers.every((p) => p.closed));
});

test("timeout keeps incomplete results useful and network changes discard stale probes", async () => {
  const { env, peers, selector, advance } = mockNetwork(servers);
  selector.warmup();
  await Promise.resolve();
  peers[2].emit();
  advance(1000);
  assert.deepEqual(selector.urls(), [b2, a]);
  assert.ok(peers.every((p) => p.closed));
  env.navigator.connection.dispatchEvent(new Event("change"));
  assert.deepEqual(selector.urls(), [a, b, c]);
  selector.warmup();
  await Promise.resolve();
  const lateCallback = peers[7].onicecandidate;
  env.dispatchEvent(new Event("offline"));
  assert.ok(peers.every((p) => p.closed));
  env.dispatchEvent(new Event("online"));
  selector.warmup();
  lateCallback({ candidate: { type: "srflx" } });
  assert.deepEqual(selector.urls(), [a, b, c]);
  env.dispatchEvent(new Event("pagehide"));
  await Promise.resolve();
  assert.ok(peers.every((p) => p.closed));
  assert.ok(!peers[8].started);
});

test("blocked WebRTC, rejected offers and no mapped address fall back and retry", async () => {
  const { env, peers, timers, selector, advance } = mockNetwork(servers);
  const Peer = env.RTCPeerConnection;
  env.RTCPeerConnection = undefined;
  selector.warmup();
  assert.deepEqual(selector.urls(), [a, b, c]);
  env.RTCPeerConnection = class extends Peer {
    createDataChannel() {
      if (this.config.iceServers[0].urls === a) throw new Error("blocked");
    }
    async createOffer() {
      if (this.config.iceServers[0].urls === b) throw new Error("blocked");
      return super.createOffer();
    }
  };
  selector.warmup();
  await new Promise((resolve) => setImmediate(resolve));
  peers[2].emit(null);
  peers[3].emit(null);
  assert.ok(peers.every((p) => p.closed));
  assert.equal(timers.size, 0);
  assert.deepEqual(selector.urls(), [a, b, c]);
  selector.warmup();
  assert.equal(peers.length, 4);
  advance(30_000);
  selector.warmup();
  assert.equal(peers.length, 8);
  advance(1000);
});

test("the session preserves TURN and sends the offer before unbundled trickle candidates", async (t) => {
  const original = globalThis.RTCPeerConnection;
  const sent = [];
  const telemetry = [];
  const log = t.mock.method(console, "info", () => {});
  const client = new OpenUUHybridClient({ onTelemetry: (evt) => telemetry.push(evt) });
  t.after(() => {
    client.close();
    if (original === undefined) delete globalThis.RTCPeerConnection;
    else globalThis.RTCPeerConnection = original;
  });
  const bundled = "candidate:2 1 UDP 234 192.168.1.3 4567 typ host";
  globalThis.RTCPeerConnection = class {
    constructor(config) { this.config = config; }
    createDataChannel() { return { close() {} }; }
    async createOffer() { return { type: "offer", sdp: "a=ice-options:trickle\r\n" }; }
    async setLocalDescription(offer) {
      this.localDescription = { ...offer, sdp: offer.sdp + "a=" + bundled + "\r\n" };
      this.iceGatheringState = "gathering";
      this.onicecandidate({ candidate: { candidate: bundled } });
      this.onicecandidate({ candidate: { candidate: srflx, sdpMid: "app", sdpMLineIndex: 2 } });
    }
    async setRemoteDescription() {}
    close() {}
  };
  client.irohSession = { send_control_json: (msg) => sent.push(JSON.parse(msg)), close() {} };
  await client.startWebRtcUpgrade({ url: " turn:example.org:3478 ", username: "u", credential: "p" });
  const [stun, turn] = client.pc.config.iceServers;
  assert.equal(stun.urls.length, 6);
  assert.ok(stun.urls.every((url) => url.startsWith("stun:")));
  assert.deepEqual(turn, { urls: "turn:example.org:3478", username: "u", credential: "p" });
  assert.deepEqual(sent.map((msg) => msg.kind), [0, 2]);
  assert.equal(sent[1].sdp_or_candidate, srflx);
  assert.equal(sent[1].mid, "app");
  assert.equal(sent[1].mline_index, 2);
  client.pc.onicecandidate({ candidate: { candidate: "late" } });
  assert.equal(sent.at(-1).sdp_or_candidate, "late");
  await client.handleWebRtcSignal({ kind: 1, sdp_or_candidate: "a=" + srflx + "\r\n" });
  client.emitTelemetry();
  assert.deepEqual(telemetry.at(-1).answerCandidates, ["srflx"]);
  assert.ok(!JSON.stringify([log.mock.calls.map((call) => call.arguments), telemetry]).includes("203.0.113.23"));
});

test("non-trickle offers collect initial candidates until completion or the original 150 ms cap", async (t) => {
  const original = globalThis.RTCPeerConnection;
  const timers = new Map();
  t.mock.method(globalThis, "setTimeout", (callback, delay) => {
    timers.set(delay, callback);
    return delay;
  });
  t.mock.method(globalThis, "clearTimeout", (id) => timers.delete(id));
  t.mock.method(console, "info", () => {});
  t.after(() => {
    if (original === undefined) delete globalThis.RTCPeerConnection;
    else globalThis.RTCPeerConnection = original;
  });
  globalThis.RTCPeerConnection = class {
    createDataChannel() { return { close() {} }; }
    async createOffer() { return { type: "offer", sdp: "a=mid:dc\r\n" }; }
    async setLocalDescription(offer) {
      this.localDescription = { ...offer, sdp: offer.sdp + "a=" + srflx + "\r\n" };
      this.iceGatheringState = "gathering";
      this.onicecandidate({ candidate: { candidate: srflx } });
    }
    close() {}
  };
  for (const complete of [true, false]) {
    const sent = [];
    const client = new OpenUUHybridClient({});
    client.irohSession = { send_control_json: (msg) => sent.push(JSON.parse(msg)), close() {} };
    const upgrading = client.startWebRtcUpgrade();
    await new Promise((resolve) => setImmediate(resolve));
    assert.equal(sent.length, 0);
    assert.ok(timers.has(150));
    if (complete) {
      client.pc.iceGatheringState = "complete";
      client.pc.onicegatheringstatechange();
    } else {
      timers.get(150)();
    }
    await upgrading;
    assert.equal(sent.length, 1);
    assert.equal(sent[0].kind, 0);
    assert.ok(sent[0].sdp_or_candidate.includes(srflx));
    client.close();
    assert.equal(timers.size, 0);
  }
});
