// Перевірка логіки сторінки учня без браузера: DOM, WebSocket і WebRTC — заглушки.
// Запуск: `node --test --test-force-exit clients/web/test/` (Node.js 20+; залежностей немає).
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import vm from "node:vm";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const source = fs.readFileSync(path.join(here, "..", "app.js"), "utf8");

class El {
  constructor(id) {
    this.id = id;
    this.dataset = {};
    this.hidden = false;
    this.textContent = "";
    this.value = "";
    this.disabled = false;
    this.attrs = {};
    this.handlers = {};
    this.classList = { toggle() {}, add() {}, remove() {} };
    this.paused = true;
    this.muted = false;
    this.volume = 1;
    this.videoWidth = 0;
    this.readyState = 0;
    this.srcObject = null;
  }
  addEventListener(type, fn) { (this.handlers[type] ||= []).push(fn); }
  removeEventListener() {}
  emit(type, event = {}) { for (const fn of this.handlers[type] || []) fn(event); }
  setAttribute(k, v) { this.attrs[k] = v; }
  getAttribute(k) { return this.attrs[k]; }
  pause() { this.paused = true; }
  play() { this.paused = false; return Promise.resolve(); }
  focus() {}
  requestFullscreen() {}
}

function setup({ webrtc = true } = {}) {
  const els = new Map();
  const get = (id) => { if (!els.has(id)) els.set(id, new El(id)); return els.get(id); };
  const sockets = [];
  const pcs = [];

  class FakeSocket {
    static OPEN = 1;
    constructor() { this.readyState = 1; this.sent = []; this.handlers = {}; sockets.push(this); }
    addEventListener(t, fn) { (this.handlers[t] ||= []).push(fn); }
    send(data) { this.sent.push(JSON.parse(data)); }
    close() { this.readyState = 3; }
    emit(t, e = {}) { for (const fn of this.handlers[t] || []) fn(e); }
    receive(msg) { this.emit("message", { data: JSON.stringify(msg) }); }
  }
  class FakePC {
    constructor() { this.iceGatheringState = "complete"; this.closed = false; this.transceivers = []; pcs.push(this); }
    addTransceiver(kind, init) { this.transceivers.push([kind, init.direction]); }
    addEventListener() {}
    removeEventListener() {}
    async createOffer() { return { type: "offer", sdp: "v=0\r\nm=video" }; }
    async setLocalDescription(d) { this.localDescription = d; }
    async setRemoteDescription(d) { this.remote = d; }
    async getStats() { return new Map(); }
    close() { this.closed = true; }
  }
  const context = {
    document: {
      getElementById: get,
      addEventListener() {},
      visibilityState: "visible",
      fullscreenElement: null,
    },
    window: {},
    navigator: { userAgent: "test", maxTouchPoints: 0 },
    location: { protocol: "http:", host: "luna.test" },
    localStorage: { getItem: () => null, setItem() {} },
    WebSocket: FakeSocket,
    MediaStream: class { constructor() { this.tracks = []; } addTrack(t) { this.tracks.push(t); } },
    setTimeout, clearTimeout, setInterval, clearInterval, Date, JSON, Promise, Error, Number, String, Boolean, Math, Object,
    console,
  };
  if (webrtc) { context.RTCPeerConnection = FakePC; context.window.RTCPeerConnection = FakePC; }
  vm.createContext(context);
  vm.runInContext(source, context);
  return { get, sockets, pcs, context };
}

const tick = () => new Promise((r) => setTimeout(r, 5));

async function join(env) {
  env.get("name").value = "Оля";
  env.get("join-form").emit("submit", { preventDefault() {} });
  const ws = env.sockets.at(-1);
  ws.emit("open");
  assert.deepEqual(ws.sent[0].type, "join");
  ws.receive({ type: "welcome", session_id: "s", participant_id: "p", name: "Оля", participants: 1 });
  return ws;
}

test("до початку демонстрації учень бачить очікування", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "idle", audio: false });
  assert.equal(env.get("stage").dataset.state, "waiting");
  assert.equal(env.get("stage-title").textContent, "Учитель ще не розпочав демонстрацію");
  assert.equal(env.get("joined-view").hidden, false);
  assert.equal(ws.sent.some((m) => m.type === "rtc_offer"), false);
});

test("демонстрація: пропозиція → відповідь → «відтворення» лише після реальних кадрів", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  assert.equal(env.get("stage").dataset.state, "connecting");
  assert.equal(env.get("stage-title").textContent, "Підключення до демонстрації…");
  const offer = ws.sent.find((m) => m.type === "rtc_offer");
  assert.ok(offer, "надіслано rtc_offer");
  assert.deepEqual(env.pcs[0].transceivers, [["video", "recvonly"], ["audio", "recvonly"]]);

  ws.receive({ type: "rtc_answer", sdp: "v=0\r\nanswer" });
  await tick();
  assert.equal(env.pcs[0].remote.type, "answer");
  // Відповідь отримано, але кадрів ще немає — «відтворення» показувати не можна.
  assert.equal(env.get("stage").dataset.state, "connecting");

  const video = env.get("video");
  env.pcs[0].ontrack({ streams: [{ id: "luna" }], track: {} });
  await tick();
  video.videoWidth = 1280;
  video.readyState = 4;
  video.paused = false;
  video.emit("playing");
  assert.equal(env.get("stage").dataset.state, "playing");
  assert.equal(env.get("controls").hidden, false);
});

test("завершення, втрата джерела і повторний початок", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  ws.receive({ type: "rtc_answer", sdp: "x" });
  await tick();
  ws.receive({ type: "share", state: "source_lost", audio: false });
  assert.equal(env.get("stage").dataset.state, "source_lost");
  assert.equal(env.pcs[0].closed, true, "медіа-з'єднання закрито");
  ws.receive({ type: "share", state: "ended", audio: false });
  assert.equal(env.get("stage-title").textContent, "Учитель завершив демонстрацію");
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  assert.equal(ws.sent.filter((m) => m.type === "rtc_offer").length, 2, "нова демонстрація → нова пропозиція");
});

test("учень, що прийшов посеред демонстрації, одразу підключається", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: false });
  await tick();
  assert.ok(ws.sent.some((m) => m.type === "rtc_offer"));
});

test("браузер без WebRTC і відхилена пропозиція дають зрозумілу помилку українською", async () => {
  const env = setup({ webrtc: false });
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  assert.equal(env.get("stage").dataset.state, "error");
  assert.match(env.get("stage-hint").textContent, /не підтримує перегляд демонстрації/);
  assert.equal(env.get("retry-button").hidden, false);

  const env2 = setup();
  const ws2 = await join(env2);
  ws2.receive({ type: "share", state: "live", audio: true });
  await tick();
  ws2.receive({ type: "error", code: "bad_offer" });
  await tick();
  assert.equal(env2.get("stage").dataset.state, "error");
});

test("завершення заняття закриває медіа й показує підсумок", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  ws.receive({ type: "session_ended" });
  assert.equal(env.get("ended-view").hidden, false);
  assert.equal(env.get("joined-view").hidden, true);
  assert.equal(env.pcs[0].closed, true);
});

test("обрив зв'язку зі сторінкою: «з'єднання втрачено», потім відновлення", async () => {
  const env = setup();
  const ws = await join(env);
  ws.receive({ type: "share", state: "live", audio: true });
  await tick();
  ws.readyState = 3;
  ws.emit("close");
  assert.equal(env.get("stage").dataset.state, "reconnecting");
  assert.equal(env.get("stage-title").textContent, "З’єднання втрачено. Спроба відновлення…");
  assert.equal(env.pcs[0].closed, true);
});
