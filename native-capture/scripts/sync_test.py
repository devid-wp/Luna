#!/usr/bin/env python3
"""Перевірка синхронізації нативного захоплення Luna (Linux) за ЕТАЛОННИМИ часами.

Еталонне джерело (luna-capture-testsource) щосекунди:
  * на 100 мс змінює колір вікна; справжній момент показу дає wp_presentation;
  * через 0,5 с грає тон 1 кГц 100 мс; момент відтворення = час графа PipeWire
    + затримка до пристрою (так роблять плеєри).
Обидві величини в CLOCK_MONOTONIC — тому самому домені, що й pts захоплення. Порівнюючи
pts, які видав backend, з еталоном, отримуємо похибку КОЖНОГО потоку
окремо (а різниця — це похибка A/V-синхронізації), незалежно від політик плеєра.

Запуск:  python3 -I scripts/sync_test.py OUT_PREFIX
Потрібно: обрати МОНІТОР у діалозі порталу. Джерело малюється шаром overlay
(wlr-layer-shell) у лівому верхньому куті, тому видиме завжди — незалежно
від фокуса й робочих просторів.
Вміст екрана й звуку не зберігається: у журналах лише числа.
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
for line in probe.stdout:  # чекаємо, поки користувач обере джерело
    print(line, end="")
    if line.startswith("затримка виведення"):
        break
else:
    sys.exit("сесія не стартувала")

time.sleep(3)  # базова ділянка
src = subprocess.Popen([os.path.join(tgt, "luna-capture-testsource"), truth_log, str(SECONDS)])
src.wait()
for line in probe.stdout:
    print(line, end="")
probe.wait()

# ------------------------------------------------------------------ аналіз
cap_v, cap_a = [], []
for l in open(cap_log):
    e = json.loads(l)
    (cap_v if e["t"] == "v" else cap_a).append(e)
truth = [json.loads(l) for l in open(truth_log)]
v_on = [t for t in truth if t["t"] == "vflash" and t["kind"] == "on"]
discards = sum(1 for t in truth if t["t"] == "vdiscard")
a_true = [t for t in truth if t["t"] == "atone"]
print(f"\nеталон: спалахів показано {len(v_on)} (не показано композитором: {discards}), тонів {len(a_true)}")
print(f"захоплення: кадрів {len(cap_v)}, аудіочанків {len(cap_a)}")
if any(t.get("presentation_clock_id") not in (None, 1) for t in truth):
    sys.exit("годинник wp_presentation не CLOCK_MONOTONIC — порівняння неможливе")

# --- відео ---
# Спалах = пара стрибків (увімк./вимк.) з інтервалом ~100 мс, у кожного частка
# змінених точок ≈ площі оверлея (320×200 від екрана). Анімації на екрані
# (вони бувають: користувач працює) під цю пару не підходять і ігноруються.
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
    print(f"відео: не знайдено пари стрибків для {v_missed} з {len(v_on)} спалахів")

# --- звук: початок тону всередині чанка за часткою амплітуди (0,15 — повна)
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
        print(f"{name}: немає даних")
        return
    print(f"{name}: n={len(xs)}  медіана {statistics.median(xs):+.1f} мс  "
          f"σ {statistics.pstdev(xs):.1f}  мін {min(xs):+.1f}  макс {max(xs):+.1f}   ({hint})")


rep("похибка pts відео (pts кадру − момент показу)", v_err, "очікуємо невелике число: кадр знімається біля показу")
rep("похибка pts звуку (початок тону − момент відтворення)", a_err, "очікуємо ≈0 ± 1 квант (10,7 мс)")
if v_err and a_err:
    off = statistics.median(v_err) - statistics.median(a_err)
    print(f"\nA/V-зсув захоплення (відео − звук): {off:+.1f} мс   (додатний: картинка відстає від звуку)")
    print("для довідки, допуск сприйняття: звук може випереджати до ~45 мс і відставати до ~125 мс (ITU-R BT.1359)")
