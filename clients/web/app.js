"use strict";

(() => {
  // ---------------------------------------------------------------------------
  // Усі тексти для учня зібрано тут (і в index.html). Мова — лише українська.
  // Сервер надсилає коди, а не тексти; тест `desktop/src/language_tests.rs` стежать,
  // щоб кожен код мав український текст.
  // ---------------------------------------------------------------------------
  const STATUS_TEXT = {
    idle: "Не підключено",
    connecting: "Підключення…",
    online: "Підключено",
    reconnecting: "З’єднання втрачено, відновлюємо…",
    offline: "Не підключено",
    ended: "Заняття завершено",
  };

  const ERROR_TEXT = {
    invalid_name: "Введіть ім’я до 40 символів без службових знаків.",
    name_taken: "Не вдалося приєднатися. Спробуйте ще раз.", // сервер більше не надсилає цей код
    session_full: "На занятті немає вільних місць.",
    session_ended: "Це заняття вже завершено.",
    already_joined: "Ви вже приєднані.",
    bad_message: "Сталася помилка обміну даними. Спробуйте ще раз.",
    join_timeout: "Час очікування вичерпано. Спробуйте ще раз.",
    share_not_active: "Учитель ще не розпочав демонстрацію.",
    bad_offer: "Цей браузер не вдалося підключити до демонстрації. Спробуйте Chrome, Safari, Firefox або Edge.",
    media_unavailable: "Не вдалося встановити відеозв’язок з комп’ютером учителя.",
    not_joined: "Спершу приєднайтеся до заняття.",
  };

  const CONNECT_FAILED = "Не вдалося підключитися до вчителя. Перевірте Wi-Fi і спробуйте ще раз.";
  // З'єднання відхилено до відкриття: посилання застаріло (нове заняття) або немає Wi-Fi.
  const LINK_REJECTED =
    "Не вдалося підключитися до заняття. Перевірте Wi-Fi. Якщо вчитель почав заняття заново, відскануйте новий QR-код.";
  const NO_TOKEN = "У посиланні бракує коду заняття. Відскануйте QR-код на екрані вчителя.";
  const GREETING = (name) => `Вітаємо, ${name}!`;

  // Стани плеєра: заголовок і підказка.
  const STAGE_TEXT = {
    waiting: {
      title: "Учитель ще не розпочав демонстрацію",
      hint: "Залишайте цю сторінку відкритою — зображення з’явиться тут автоматично.",
    },
    connecting: { title: "Підключення до демонстрації…", hint: "" },
    reconnecting: { title: "З’єднання втрачено. Спроба відновлення…", hint: "" },
    ended: {
      title: "Учитель завершив демонстрацію",
      hint: "Коли вчитель розпочне нову, вона з’явиться тут.",
    },
    source_lost: {
      title: "Учитель більше не передає зображення",
      hint: "Джерело демонстрації зникло. Зачекайте: показ може відновитися.",
    },
    error: { title: "Не вдалося отримати демонстрацію", hint: "" },
  };

  // Параметри фрагмента адреси (після «#»): `k` — токен заняття з QR-коду,
  // `stats` — діагностика якості. Фрагмент браузер не надсилає в HTTP-запитах.
  const HASH = (() => {
    const out = {};
    for (const part of String(location.hash || "").replace(/^#/, "").split("&")) {
      if (!part) continue;
      const eq = part.indexOf("=");
      const key = eq < 0 ? part : part.slice(0, eq);
      let value = "";
      try {
        value = eq < 0 ? "" : decodeURIComponent(part.slice(eq + 1));
      } catch { /* пошкоджений фрагмент — параметр ігнорується */ }
      out[key] = value;
    }
    return out;
  })();
  // Токен перевіряє сервер; тут лише відкидаємо явно некоректне значення.
  const TOKEN = /^[0-9a-f]{32}$/.test(HASH.k || "") ? HASH.k : null;

  // Діагностика якості (лише з адресою «…#stats»): що браузер справді показує.
  const QUALITY_TEXT = (q) =>
    `Показ ${q.render} кадр/с · декодування ${q.decode} кадр/с · втрати ${q.loss}% · ${q.size} · ${q.mbps} Мбіт/с`;

  const PLAYER_TEXT = {
    mute: "Вимкнути звук",
    unmute: "Увімкнути звук",
    enterFullscreen: "На весь екран",
    exitFullscreen: "Вийти з повноекранного режиму",
  };

  const WATCH_ERROR_HINT = {
    unsupported: "Цей браузер не підтримує перегляд демонстрації. Спробуйте Chrome, Safari, Firefox або Edge.",
    media: ERROR_TEXT.media_unavailable + " Перевірте Wi-Fi та доступність UDP для WebRTC. Спробуйте мережу Luna замість шкільної та повторіть підключення.",
    timeout: "Комп’ютер учителя не відповів. Перевірте Wi-Fi і спробуйте ще раз.",
    playback: "Браузер не зміг показати відео. Спробуйте ще раз або оновіть сторінку.",
  };

  // ---------------------------------------------------------------------------

  const NAME_KEY = "luna.name";
  const VOLUME_KEY = "luna.volume";
  const RETRY_DELAYS_MS = [1000, 2000, 4000, 5000];
  const WATCH_RETRY_DELAYS_MS = [1000, 2000, 3000, 5000];
  const WATCH_MAX_ATTEMPTS = 5; // підряд без жодного відтвореного кадру
  const ICE_GATHER_MS = 2500;
  const ANSWER_TIMEOUT_MS = 12000;
  const STALL_MS = 7000;

  const $ = (id) => document.getElementById(id);
  const statusEl = $("status");
  const form = $("join-form");
  const nameInput = $("name");
  const joinButton = $("join-button");
  const errorEl = $("error");
  const page = $("page");
  const views = { join: $("join-view"), joined: $("joined-view"), ended: $("ended-view") };
  const stageEl = $("stage");
  const player = $("player");
  const video = $("video");
  const stageTitle = $("stage-title");
  const stageHint = $("stage-hint");
  const retryButton = $("retry-button");
  const unmuteButton = $("unmute-button");
  const controls = $("controls");
  const muteButton = $("mute-button");
  const muteIcon = $("mute-icon");
  const volumeInput = $("volume");
  const audioNote = $("audio-note");
  const fullscreenButton = $("fullscreen-button");
  const qualityEl = $("quality");

  let socket = null;
  let joinedName = null; // ім'я після першого успішного приєднання
  let retryCount = 0;
  let retryTimer = null;
  let finished = false;

  // ---- загальний інтерфейс ----

  function setStatus(state) {
    statusEl.dataset.state = state === "reconnecting" ? "connecting" : state === "ended" ? "idle" : state;
    statusEl.textContent = STATUS_TEXT[state];
  }

  function showView(name) {
    for (const [key, el] of Object.entries(views)) el.hidden = key !== name;
    page.classList.toggle("wide", name === "joined");
  }

  function showError(text) {
    errorEl.textContent = text || "";
    errorEl.hidden = !text;
  }

  function setBusy(busy) {
    joinButton.disabled = busy;
    nameInput.disabled = busy;
  }

  // Єдина підказка серверу: iPadOS Safari видає себе за Mac, а Android-браузер
  // може повідомити «mobile». Жодних інших даних про пристрій не збираємо.
  function deviceHint() {
    try {
      const uaData = navigator.userAgentData;
      if (uaData && uaData.mobile === true) return "phone";
      if (/Macintosh/.test(navigator.userAgent) && navigator.maxTouchPoints > 1) return "tablet";
    } catch { /* підказка необов'язкова */ }
    return null;
  }

  function send(message) {
    if (socket && socket.readyState === WebSocket.OPEN) {
      socket.send(JSON.stringify(message));
      return true;
    }
    return false;
  }

  // ---- плеєр демонстрації ----

  const share = { state: "idle", audio: false };
  const watch = {
    generation: 0,
    pc: null,
    attempts: 0, // невдалих спроб підряд
    retryTimer: null,
    stallTimer: null,
    disconnectTimer: null,
    answer: null, // очікування rtc_answer: { generation, resolve, reject }
    everPlayed: false, // чи показувалось відео в поточній демонстрації
    lastBytes: -1,
    lastProgress: 0,
    wakeLock: null,
  };
  let userMuted = false;
  let stage = "waiting";

  function setStage(name, hint) {
    stage = name;
    stageEl.dataset.state = name;
    const isPlaying = name === "playing";
    controls.hidden = !isPlaying;
    if (!isPlaying) unmuteButton.hidden = true;
    retryButton.hidden = name !== "error";
    const text = STAGE_TEXT[name];
    if (text) {
      stageTitle.textContent = text.title;
      const h = hint || text.hint;
      stageHint.textContent = h;
      stageHint.hidden = !h;
    }
    if (isPlaying) updateAudioUi();
    if (isPlaying) startQuality();
    else stopQuality();
  }

  // ---- якість перегляду ----
  // Раз на 2 с: скільки кадрів браузер справді показав (requestVideoFrameCallback),
  // декодував, втратив і відкинув. Звіт іде вчителю (у журнал Luna) — так видно
  // реальну плавність на телефоні, а не лише те, що пакети надходять.
  const QUALITY_MS = (typeof window !== "undefined" && window.LUNA_QUALITY_MS) || 2000;
  const quality = { timer: null, shown: 0, rvfc: false, last: null };

  function countShown() {
    if (!quality.rvfc) return;
    quality.shown += 1;
    video.requestVideoFrameCallback(countShown);
  }

  function startQuality() {
    if (quality.timer) return;
    quality.shown = 0;
    quality.last = null;
    quality.rvfc = typeof video.requestVideoFrameCallback === "function";
    if (quality.rvfc) video.requestVideoFrameCallback(countShown);
    quality.timer = setInterval(reportQuality, QUALITY_MS);
  }

  function stopQuality() {
    clearInterval(quality.timer);
    quality.timer = null;
    quality.rvfc = false;
    if (qualityEl) qualityEl.hidden = true;
  }

  const decimal = (v, digits) => v.toFixed(digits).replace(".", ",");

  async function reportQuality() {
    const pc = watch.pc;
    if (!pc || stage !== "playing") return;
    let inbound = null;
    try {
      (await pc.getStats()).forEach((r) => {
        if (r.type === "inbound-rtp" && r.kind === "video") inbound = r;
      });
    } catch { /* статистика недоступна */ }
    const pq = typeof video.getVideoPlaybackQuality === "function" ? video.getVideoPlaybackQuality() : null;
    const num = (v) => (typeof v === "number" && Number.isFinite(v) ? v : null);
    const now = {
      t: Date.now(),
      shown: quality.shown,
      decoded: num(inbound && inbound.framesDecoded),
      lost: num(inbound && inbound.packetsLost),
      received: num(inbound && inbound.packetsReceived),
      bytes: num(inbound && inbound.bytesReceived),
      total: num(pq && pq.totalVideoFrames),
      dropped: num(pq && pq.droppedVideoFrames),
    };
    const prev = quality.last;
    quality.last = now;
    if (!prev) return;
    const dt = (now.t - prev.t) / 1000;
    if (dt <= 0) return;
    const delta = (k) => (now[k] !== null && prev[k] !== null ? Math.max(0, now[k] - prev[k]) : 0);
    // Без requestVideoFrameCallback — оцінка з getVideoPlaybackQuality (показані = усі − відкинуті).
    const rendered = quality.rvfc ? delta("shown") : Math.max(0, delta("total") - delta("dropped"));
    const report = {
      type: "viewer_stats",
      render_fps: rendered / dt,
      decode_fps: delta("decoded") / dt,
      frames_dropped: delta("dropped"),
      packets_lost: delta("lost"),
      packets_received: delta("received"),
      jitter_ms: (num(inbound && inbound.jitter) || 0) * 1000,
      kbps: (delta("bytes") * 8) / 1000 / dt,
      width: video.videoWidth || 0,
      height: video.videoHeight || 0,
    };
    send(report);
    if (qualityEl && "stats" in HASH) {
      const packets = report.packets_lost + report.packets_received;
      qualityEl.textContent = QUALITY_TEXT({
        render: decimal(report.render_fps, 1),
        decode: decimal(report.decode_fps, 1),
        loss: decimal(packets ? (report.packets_lost / packets) * 100 : 0, 1),
        size: `${report.width}×${report.height}`,
        mbps: decimal(report.kbps / 1000, 1),
      });
      qualityEl.hidden = false;
    }
  }

  function updateAudioUi() {
    const hasAudio = share.audio;
    audioNote.hidden = hasAudio;
    muteButton.disabled = !hasAudio;
    volumeInput.disabled = !hasAudio;
    if (!hasAudio) unmuteButton.hidden = true;
    const silent = video.muted || video.volume === 0;
    muteIcon.setAttribute("d", silent ? ICON_MUTED : ICON_SOUND);
    const label = silent ? PLAYER_TEXT.unmute : PLAYER_TEXT.mute;
    muteButton.setAttribute("aria-label", label);
    muteButton.setAttribute("aria-pressed", String(silent));
  }

  const ICON_SOUND = "M3 9v6h4l5 5V4L7 9H3zm13.5 3A4.5 4.5 0 0 0 14 7.97v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z";
  const ICON_MUTED = "M16.5 12A4.5 4.5 0 0 0 14 7.97v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51A8.8 8.8 0 0 0 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06a8.99 8.99 0 0 0 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z";

  function maybePlaying() {
    if (stage === "playing" || !video.srcObject) return;
    // «Відтворення» лише тоді, коли браузер справді показує кадри.
    if (video.videoWidth > 0 && !video.paused && video.readyState >= 2) {
      watch.attempts = 0;
      watch.everPlayed = true;
      watch.lastProgress = Date.now();
      setStage("playing");
      requestWakeLock();
    }
  }
  for (const ev of ["playing", "loadeddata", "resize", "timeupdate"]) video.addEventListener(ev, maybePlaying);
  video.addEventListener("volumechange", () => {
    if (stage === "playing") updateAudioUi();
  });

  async function startPlayback() {
    // Спочатку зі звуком (сторінку відкрито жестом учня); якщо браузер забороняє — без звуку
    // і з кнопкою «Увімкнути звук».
    video.muted = userMuted;
    try {
      await video.play();
    } catch (error) {
      if (error && error.name === "NotAllowedError" && !video.muted) {
        video.muted = true;
        try {
          await video.play();
          if (share.audio) unmuteButton.hidden = false;
        } catch {
          failWatch("playback");
        }
      } else if (!error || error.name !== "AbortError") {
        failWatch("playback");
      }
    }
  }

  function closePeer() {
    const pc = watch.pc;
    watch.pc = null;
    if (pc) {
      pc.ontrack = null;
      pc.onconnectionstatechange = null;
      try { pc.close(); } catch { /* уже закрито */ }
    }
    clearInterval(watch.stallTimer);
    clearTimeout(watch.disconnectTimer);
    if (watch.answer) {
      const waiting = watch.answer;
      watch.answer = null;
      waiting.reject(new Error("cancelled"));
    }
  }

  // Повністю зупиняє перегляд і звільняє ресурси браузера.
  function stopWatching(notifyServer) {
    watch.generation += 1;
    clearTimeout(watch.retryTimer);
    closePeer();
    video.pause();
    video.srcObject = null;
    releaseWakeLock();
    if (notifyServer) send({ type: "rtc_stop" });
  }

  function waitForIce(pc) {
    return new Promise((resolve) => {
      if (pc.iceGatheringState === "complete") return resolve();
      const done = () => {
        clearTimeout(timer);
        pc.removeEventListener("icegatheringstatechange", onChange);
        resolve();
      };
      const onChange = () => { if (pc.iceGatheringState === "complete") done(); };
      const timer = setTimeout(done, ICE_GATHER_MS);
      pc.addEventListener("icegatheringstatechange", onChange);
    });
  }

  function waitForAnswer(generation) {
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        watch.answer = null;
        reject(new Error("timeout"));
      }, ANSWER_TIMEOUT_MS);
      watch.answer = {
        generation,
        resolve: (sdp) => { clearTimeout(timer); resolve(sdp); },
        reject: (error) => { clearTimeout(timer); reject(error); },
      };
    });
  }

  async function startWatching() {
    if (share.state !== "live" || finished || !joinedName) return;
    if (!socket || socket.readyState !== WebSocket.OPEN) return;
    const generation = ++watch.generation;
    clearTimeout(watch.retryTimer);
    closePeer();
    video.srcObject = null;
    setStage(watch.everPlayed ? "reconnecting" : "connecting");

    if (!window.RTCPeerConnection) return failWatch("unsupported");
    try {
      // Без ICE-серверів: лише локальна мережа, інтернет не потрібен.
      const pc = new RTCPeerConnection({ iceServers: [] });
      watch.pc = pc;
      pc.addTransceiver("video", { direction: "recvonly" });
      pc.addTransceiver("audio", { direction: "recvonly" });
      pc.ontrack = (event) => {
        if (generation !== watch.generation) return;
        const stream = event.streams[0] || video.srcObject || new MediaStream();
        if (!event.streams[0]) stream.addTrack(event.track);
        if (video.srcObject !== stream) {
          video.srcObject = stream;
          startPlayback();
        }
      };
      pc.onconnectionstatechange = () => {
        if (generation !== watch.generation) return;
        clearTimeout(watch.disconnectTimer);
        if (pc.connectionState === "failed") {
          scheduleWatchRetry();
        } else if (pc.connectionState === "disconnected") {
          // Короткі збої Wi-Fi часто зникають самі.
          watch.disconnectTimer = setTimeout(() => {
            if (generation === watch.generation) scheduleWatchRetry();
          }, 4000);
        }
      };
      await pc.setLocalDescription(await pc.createOffer());
      await waitForIce(pc);
      if (generation !== watch.generation) return;
      const pending = waitForAnswer(generation);
      if (!send({ type: "rtc_offer", sdp: pc.localDescription.sdp })) throw new Error("socket");
      const sdp = await pending;
      if (generation !== watch.generation) return;
      await pc.setRemoteDescription({ type: "answer", sdp });
      watch.lastBytes = -1;
      watch.lastProgress = Date.now();
      clearInterval(watch.stallTimer);
      watch.stallTimer = setInterval(() => checkStall(generation), 2000);
    } catch (error) {
      if (generation !== watch.generation) return;
      if (error && error.message === "timeout") return scheduleWatchRetry("timeout");
      if (error && error.message === "server-error") return; // уже оброблено в handleMessage
      scheduleWatchRetry();
    }
  }

  // Якщо байти перестали надходити, хоча демонстрація йде, — відновлюємо з'єднання.
  async function checkStall(generation) {
    const pc = watch.pc;
    if (!pc || generation !== watch.generation) return;
    try {
      const stats = await pc.getStats();
      let bytes = 0;
      stats.forEach((report) => {
        if (report.type === "inbound-rtp" && report.kind === "video") bytes += report.bytesReceived || 0;
      });
      if (generation !== watch.generation) return;
      if (bytes !== watch.lastBytes) {
        watch.lastBytes = bytes;
        watch.lastProgress = Date.now();
      } else if (Date.now() - watch.lastProgress > STALL_MS) {
        scheduleWatchRetry();
      }
    } catch { /* статистика недоступна — покладаємось на стан з'єднання */ }
  }

  function scheduleWatchRetry(reason) {
    if (share.state !== "live" || finished) return;
    const generation = ++watch.generation;
    closePeer();
    video.pause();
    video.srcObject = null;
    watch.attempts += 1;
    if (watch.attempts >= WATCH_MAX_ATTEMPTS && !watch.everPlayed) {
      return failWatch(reason === "timeout" ? "timeout" : "media");
    }
    setStage(watch.everPlayed ? "reconnecting" : "connecting");
    const delay = WATCH_RETRY_DELAYS_MS[Math.min(watch.attempts - 1, WATCH_RETRY_DELAYS_MS.length - 1)];
    watch.retryTimer = setTimeout(() => {
      if (generation === watch.generation) startWatching();
    }, delay);
  }

  function failWatch(kind) {
    watch.generation += 1;
    clearTimeout(watch.retryTimer);
    closePeer();
    video.pause();
    video.srcObject = null;
    releaseWakeLock();
    setStage("error", WATCH_ERROR_HINT[kind] || WATCH_ERROR_HINT.media);
  }

  async function requestWakeLock() {
    try {
      if (navigator.wakeLock && !watch.wakeLock) {
        watch.wakeLock = await navigator.wakeLock.request("screen");
        watch.wakeLock.addEventListener("release", () => { watch.wakeLock = null; });
      }
    } catch { /* не критично */ }
  }

  function releaseWakeLock() {
    try { if (watch.wakeLock) watch.wakeLock.release(); } catch { /* вже звільнено */ }
    watch.wakeLock = null;
  }

  // Єдине місце, де стан демонстрації від сервера застосовується до сторінки.
  function applyShare(state, audio) {
    const previous = share.state;
    share.state = state;
    share.audio = Boolean(audio);
    if (state === "live") {
      if (previous !== "live") {
        watch.attempts = 0;
        // Після обриву зв'язку зі сторінкою вчитель і далі показує екран: це відновлення, а не початок.
        if (previous !== "link-lost") watch.everPlayed = false;
        startWatching();
      } else if (stage === "playing") {
        updateAudioUi();
      }
      return;
    }
    stopWatching(false);
    watch.everPlayed = false;
    setStage(state === "ended" ? "ended" : state === "source_lost" ? "source_lost" : "waiting");
  }

  // ---- керування звуком і повним екраном ----

  function loadVolume() {
    try {
      const saved = JSON.parse(localStorage.getItem(VOLUME_KEY) || "null");
      if (saved && typeof saved.volume === "number") {
        video.volume = Math.min(1, Math.max(0, saved.volume));
        userMuted = Boolean(saved.muted);
      }
    } catch { /* localStorage недоступний */ }
    volumeInput.value = String(video.volume);
  }

  function saveVolume() {
    try { localStorage.setItem(VOLUME_KEY, JSON.stringify({ volume: video.volume, muted: userMuted })); } catch { /* приватний режим */ }
  }

  // iOS не дозволяє змінювати гучність програмно — лишається лише вимкнення звуку.
  function volumeIsSettable() {
    const old = video.volume;
    video.volume = 0.5;
    const ok = Math.abs(video.volume - 0.5) < 0.01;
    video.volume = old;
    return ok;
  }

  muteButton.addEventListener("click", () => {
    userMuted = !(video.muted || video.volume === 0);
    video.muted = userMuted;
    if (!userMuted && video.volume === 0) {
      video.volume = 1;
      volumeInput.value = "1";
    }
    unmuteButton.hidden = true;
    saveVolume();
    updateAudioUi();
  });

  unmuteButton.addEventListener("click", () => {
    userMuted = false;
    video.muted = false;
    unmuteButton.hidden = true;
    video.play().catch(() => {});
    saveVolume();
    updateAudioUi();
  });

  volumeInput.addEventListener("input", () => {
    video.volume = Number(volumeInput.value);
    userMuted = video.volume === 0;
    video.muted = userMuted;
    unmuteButton.hidden = true;
    saveVolume();
    updateAudioUi();
  });

  function fullscreenElement() {
    return document.fullscreenElement || document.webkitFullscreenElement || null;
  }

  function toggleFullscreen() {
    if (fullscreenElement()) {
      (document.exitFullscreen || document.webkitExitFullscreen).call(document);
    } else if (player.requestFullscreen || player.webkitRequestFullscreen) {
      (player.requestFullscreen || player.webkitRequestFullscreen).call(player);
    } else if (video.webkitEnterFullscreen) {
      video.webkitEnterFullscreen(); // iPhone Safari
    }
  }

  function updateFullscreenUi() {
    const on = Boolean(fullscreenElement());
    const label = on ? PLAYER_TEXT.exitFullscreen : PLAYER_TEXT.enterFullscreen;
    fullscreenButton.setAttribute("aria-label", label);
  }

  fullscreenButton.addEventListener("click", toggleFullscreen);
  video.addEventListener("dblclick", toggleFullscreen);
  document.addEventListener("fullscreenchange", updateFullscreenUi);
  document.addEventListener("webkitfullscreenchange", updateFullscreenUi);
  retryButton.addEventListener("click", () => {
    watch.attempts = 0;
    startWatching();
  });
  document.addEventListener("visibilitychange", () => {
    // Після повернення на вкладку знову просимо екранний замок і перевіряємо відтворення.
    if (document.visibilityState === "visible" && stage === "playing") {
      requestWakeLock();
      if (video.paused) video.play().catch(() => {});
    }
  });

  // ---- з'єднання із сервером ----

  function connect(name) {
    if (!TOKEN) {
      setStatus("idle");
      setBusy(false);
      showError(NO_TOKEN);
      return;
    }
    const scheme = location.protocol === "https:" ? "wss" : "ws";
    // Токен — лише в адресі встановлення з'єднання; у повідомленнях він не передається.
    const ws = new WebSocket(`${scheme}://${location.host}/ws?k=${TOKEN}`);
    socket = ws;
    let opened = false;

    ws.addEventListener("open", () => {
      opened = true;
      const message = { type: "join", name };
      const hint = deviceHint();
      if (hint) message.hints = { device_type: hint };
      ws.send(JSON.stringify(message));
    });

    ws.addEventListener("message", (event) => {
      let msg;
      try {
        msg = JSON.parse(event.data);
      } catch {
        return;
      }
      handleMessage(msg);
    });

    ws.addEventListener("close", () => {
      if (socket !== ws || finished) return;
      socket = null;
      if (joinedName) {
        // Сервер закриває медіа-з'єднання разом зі сторінкою — закриваємо й свій бік.
        const wasWatching = share.state === "live";
        stopWatching(false);
        if (wasWatching) {
          // Фактичний стан сервер повідомить після повторного приєднання.
          share.state = "link-lost";
          setStage("reconnecting");
        }
        scheduleReconnect();
      } else {
        setStatus("offline");
        setBusy(false);
        if (errorEl.hidden) showError(opened ? CONNECT_FAILED : LINK_REJECTED);
      }
    });
  }

  function endSession() {
    finished = true;
    stopWatching(false);
    setStatus("ended");
    showView("ended");
    if (fullscreenElement()) {
      try { (document.exitFullscreen || document.webkitExitFullscreen).call(document); } catch { /* не критично */ }
    }
  }

  function handleMessage(msg) {
    switch (msg.type) {
      case "welcome":
        joinedName = msg.name;
        retryCount = 0;
        try { localStorage.setItem(NAME_KEY, msg.name); } catch { /* приватний режим */ }
        $("greeting").textContent = GREETING(msg.name);
        $("count").textContent = String(msg.participants);
        showError("");
        setStatus("online");
        showView("joined");
        break;
      case "participants_changed":
        $("count").textContent = String(msg.count);
        break;
      case "share":
        applyShare(msg.state, msg.audio);
        break;
      case "rtc_answer":
        if (watch.answer) {
          const waiting = watch.answer;
          watch.answer = null;
          waiting.resolve(msg.sdp);
        }
        break;
      case "session_ended":
        endSession();
        break;
      case "error":
        if (joinedName && msg.code === "name_taken") {
          // Старе з'єднання ще не закрите на сервері — спробуємо пізніше.
          break;
        }
        if (msg.code === "session_ended") {
          endSession();
          break;
        }
        if (joinedName) {
          handleShareError(msg.code);
          break;
        }
        setBusy(false);
        showError(ERROR_TEXT[msg.code] || ERROR_TEXT.bad_message);
        setStatus("idle");
        break;
    }
  }

  function handleShareError(code) {
    if (code === "share_not_active") return; // стан демонстрації вже в дорозі
    if (!watch.answer) return;
    const waiting = watch.answer;
    watch.answer = null;
    waiting.reject(new Error("server-error"));
    if (code === "bad_offer") failWatch("unsupported");
    else scheduleWatchRetry("media");
  }

  function scheduleReconnect() {
    setStatus("reconnecting");
    const delay = RETRY_DELAYS_MS[Math.min(retryCount, RETRY_DELAYS_MS.length - 1)];
    retryCount += 1;
    clearTimeout(retryTimer);
    retryTimer = setTimeout(() => connect(joinedName), delay);
  }

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const name = nameInput.value.trim();
    if (!name) {
      showError(ERROR_TEXT.invalid_name);
      nameInput.focus();
      return;
    }
    showError("");
    setBusy(true);
    setStatus("connecting");
    if (socket) {
      const old = socket;
      socket = null;
      old.close();
    }
    connect(name);
  });

  try {
    const saved = localStorage.getItem(NAME_KEY);
    if (saved) nameInput.value = saved;
  } catch { /* localStorage недоступний */ }
  if (!volumeIsSettable()) volumeInput.hidden = true;
  loadVolume();
  if (!(player.requestFullscreen || player.webkitRequestFullscreen || video.webkitEnterFullscreen)) {
    fullscreenButton.hidden = true;
  }
  setStage("waiting");
  setStatus("idle");
  if (!TOKEN) showError(NO_TOKEN);
})();
