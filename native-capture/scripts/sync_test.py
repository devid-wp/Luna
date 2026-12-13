#!/usr/bin/env python3
"""Проверка синхронизации нативного захвата Luna (Linux) по ЭТАЛОННЫМ временам.

Эталонный источник (luna-capture-testsource) раз в секунду:
  * на 100 мс меняет цвет окна; реальный момент показа даёт wp_presentation;
  * через 0,5 с играет тон 1 кГц 100 мс; момент излучения = время графа PipeWire
    + задержка до устройства (как это делают плееры).
Обе величины в CLOCK_MONOTONIC — том же домене, что и pts захвата. Сравнивая
pts, которые выдал backend, с эталоном, получаем ошибку КАЖДОГО потока
отдельно (и разность — это ошибка A/V-синхронизации), независимо от политик плеера.

Запуск:  python3 -I scripts/sync_test.py OUT_PREFIX
Нужно: выбрать МОНИТОР в диалоге портала. Источник рисуется слоем overlay
(wlr-layer-shell) в левом верхнем углу, поэтому виден всегда — независимо
от фокуса и рабочих пространств.
Содержимое экрана и звука не сохраняется: в логах только числа.
"""
import json, os, shutil, statistics, subprocess, sys, time

prefix = sys.argv[1]
here = os.path.dirname(os.path.abspath(__file__))
tgt = os.path.join(here, "..", "target", "release")
cap_log, truth_log = prefix + "_capture.jsonl", prefix + "_truth.jsonl"
SECONDS = 12


probe = subprocess.Popen(
    [os.path.join(tgt, "luna-capture-probe"), "--video", "--audio",
     "--seconds", str(SECONDS + 8), "--tone-hz", "1000", "--jsonl", cap_log],
    stdout=subprocess.PIPE, text=True, bufsize=1)
for line in probe.stdout:  # ждём, пока пользователь выберет источник
    print(line, end="")
    if line.startswith("задержка вывода"):
        break
else:
    sys.exit("сессия не стартовала")

time.sleep(3)  # базовый участок
src = subprocess.Popen([os.path.join(tgt, "luna-capture-testsource"), truth_log, str(SECONDS)])
src.wait()
for line in probe.stdout:
    print(line, end="")
probe.wait()

# ------------------------------------------------------------------ анализ
cap_v, cap_a = [], []
for l in open(cap_log):
    e = json.loads(l)
    (cap_v if e["t"] == "v" else cap_a).append(e)
truth = [json.loads(l) for l in open(truth_log)]
v_on = [t for t in truth if t["t"] == "vflash" and t["kind"] == "on"]
discards = sum(1 for t in truth if t["t"] == "vdiscard")
a_true = [t for t in truth if t["t"] == "atone"]
print(f"\nэталон: вспышек показано {len(v_on)} (не показано композитором: {discards}), тонов {len(a_true)}")
print(f"захват: кадров {len(cap_v)}, аудио-чанков {len(cap_a)}")
if any(t.get("presentation_clock_id") not in (None, 1) for t in truth):
    sys.exit("часы wp_presentation не CLOCK_MONOTONIC — сравнение невозможно")

# --- видео ---
# Вспышка = пара скачков (вкл/выкл) с интервалом ~100 мс, у каждого доля
# изменённых точек ≈ площади оверлея (320×200 от экрана). Анимации на экране
# (они бывают: пользователь работает) под эту пару не подходят и игнорируются.
OVERLAY = 320 * 200
v_err, v_missed = [], 0
for t in v_on:
    T = t["present_ns"]
    best = None
    for a_ in cap_v:
        if not (T - 120e6 <= a_["pts"] <= T + 120e6):
            continue
        expect = OVERLAY / (a_["w"] * a_["h"])
        if not (expect * 0.4 <= a_["changed"] <= expect * 2.0 + 0.01):
            continue
        for b_ in cap_v:
            d = b_["pts"] - a_["pts"]
            if 85e6 <= d <= 115e6 and expect * 0.4 <= b_["changed"] <= expect * 2.0 + 0.01:
                if best is None or abs(a_["pts"] - T) < abs(best["pts"] - T):
                    best = a_
                break
    if best is None:
        v_missed += 1
    else:
        v_err.append((best["pts"] - T) / 1e6)
if v_missed:
    print(f"видео: не найдено пары скачков для {v_missed} из {len(v_on)} вспышек")

# --- звук: начало тона внутри чанка по доле амплитуды (0,15 — полная)
a_err = []
for t in a_true:
    E = t["emit_ns"]
    win = [c for c in cap_a if E - 80e6 <= c["pts"] <= E + 250e6]
    hit = next((c for c in win if c["tone"] >= 0.03), None)
    if not hit:
        continue
    dur = hit["frames"] / hit["rate"] * 1e9
    frac = min(1.0, hit["tone"] / 0.15)
    onset = hit["pts"] + (1.0 - frac) * dur
    a_err.append((onset - E) / 1e6)


def rep(name, xs, hint):
    if not xs:
        print(f"{name}: нет данных")
        return
    print(f"{name}: n={len(xs)}  медиана {statistics.median(xs):+.1f} мс  "
          f"σ {statistics.pstdev(xs):.1f}  мин {min(xs):+.1f}  макс {max(xs):+.1f}   ({hint})")


rep("ошибка pts видео (pts кадра − момент показа)", v_err, "ожидаем небольшое число: кадр снимается около показа")
rep("ошибка pts звука (начало тона − момент излучения)", a_err, "ожидаем ≈0 ± 1 квант (10,7 мс)")
if v_err and a_err:
    off = statistics.median(v_err) - statistics.median(a_err)
    print(f"\nA/V-смещение захвата (видео − звук): {off:+.1f} мс   (положительное: картинка отстаёт от звука)")
    print("для справки, допуск восприятия: звук может опережать до ~45 мс и отставать до ~125 мс (ITU-R BT.1359)")
