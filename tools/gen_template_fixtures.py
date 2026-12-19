#!/usr/bin/env python3
"""Generates the 54-case template-matching oracle suite (cv2 4.11 `TM_CCOEFF_NORMED`).

Outputs `testdata/template_fixtures/manifest.json` + PNG frames.
Deterministic: same seed + same resource snapshot => byte-identical manifest.

Usage (from maa-rs/):
    python3 tools/gen_template_fixtures.py \
        --resource vendor/MaaAssistantArknights/resource \
        --out testdata/template_fixtures
"""
import argparse
import json
import os
import shutil

import cv2
import numpy as np

SEED = 20261217
BASELINE_W, BASELINE_H = 1280, 720
TOLERANCE = 0.001
TEMPLATES = [
    "Roguelike/Sami/Sami@Roguelike@StageVerticalEncounter.png",
    "items/emoticon_originium_slug.png",
    "infrast/Bskill_train_caster&supporter1.png",
    "items/main17_spitem_1.png",
    "Roguelike/Sami/Sami@Roguelike@FoldartalUseOnWindAndRain.png",
    "infrast/Bskill_man_spd_double2.png",
    "items/act53side_token_photo.png",
    "Roguelike/Sami/Sami@Roguelike@OnStage_2.png",
    "Roguelike/Sarkaz/Sarkaz@Roguelike@StageCanReconstructConfirmTrader.png",
    "infrast/Bskill_tra_spd&limit5.png",
    "items/act2enemyduel_milestone_point.png",
    "items/act13side_token_card.png",
    "infrast/Bskill_ws_asc2.png",
    "StageNavigation/Episode/05@EnterEpisodeNew.png",
    "RA/Reclamation3/RelaunchAnchor@RA@PlotLog.png",
    "items/ap_supply_lt_60.png",
]


def make_bg(w, h, seed):
    rng = np.random.default_rng(SEED + seed)
    small = rng.integers(24, 232, size=(8, 12, 3), dtype=np.uint8)
    bg = cv2.resize(small, (w, h), interpolation=cv2.INTER_CUBIC)
    # gentle vertical gradient keeps plenty of local variance
    grad = np.linspace(-18, 18, h, dtype=np.float32)[:, None, None]
    bg = np.clip(bg.astype(np.float32) + grad, 0, 255).astype(np.uint8)
    return bg


def oracle(frame, tpl, roi=None):
    if roi is None:
        search = frame
        ox, oy = 0, 0
    else:
        rx, ry, rw, rh = roi
        search = frame[ry:ry + rh, rx:rx + rw]
        ox, oy = rx, ry
    res = cv2.matchTemplate(search, tpl, cv2.TM_CCOEFF_NORMED)
    _, maxv, _, maxl = cv2.minMaxLoc(res)
    th, tw = tpl.shape[:2]
    return float(maxv), [int(ox + maxl[0]), int(oy + maxl[1]), int(tw), int(th)]


def load_templates(resource):
    out = {}
    for rel in TEMPLATES:
        p = os.path.join(resource, "template", rel)
        img = cv2.imread(p, cv2.IMREAD_COLOR)
        if img is None:
            raise SystemExit(f"cannot read template {p}")
        out[rel] = img
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--resource", default="vendor/MaaAssistantArknights/resource")
    ap.add_argument("--out", default="testdata/template_fixtures")
    args = ap.parse_args()

    tpls = load_templates(args.resource)
    names = list(TEMPLATES)
    frames_dir = os.path.join(args.out, "frames")
    if os.path.isdir(args.out):
        shutil.rmtree(args.out)
    os.makedirs(frames_dir)

    fixtures = []
    rng = np.random.default_rng(SEED)

    # ---------- A. 42 full-frame fixtures: 6 frames × 7 pasted real templates ----------
    for f in range(6):
        frame = make_bg(BASELINE_W, BASELINE_H, f + 1)
        placed = []
        for slot in range(7):
            name = names[(f * 7 + slot) % len(names)]
            tpl = tpls[name]
            th, tw = tpl.shape[:2]
            col, row = slot % 4, slot // 4
            cell_x, cell_y = col * 320, row * 360
            jx = int(rng.integers(24, max(25, 320 - tw - 24)))
            jy = int(rng.integers(40, max(41, 360 - th - 40)))
            x, y = cell_x + jx, cell_y + jy
            frame[y:y + th, x:x + tw] = tpl
            placed.append((name, x, y))
        frame_rel = f"frames/frame_{f:02d}.png"
        cv2.imwrite(os.path.join(args.out, frame_rel), frame)
        for (name, x, y) in placed:
            score, rect = oracle(frame, tpls[name])
            threshold = 0.8 if (x + y) % 3 else 0.95
            fixtures.append({
                "id": f"full_f{f:02d}_{name.split('/')[-1].replace('.png', '')[:24]}",
                "kind": "full",
                "frame": frame_rel,
                "template": name,
                "roi": None,
                "threshold": threshold,
                "expected": {"score": score, "rect": rect, "matched": score >= threshold},
            })

    # ---------- B. 6 negative-threshold fixtures: best-matching-but-absent template ----------
    for f in range(6):
        frame = cv2.imread(os.path.join(args.out, f"frames/frame_{f:02d}.png"), cv2.IMREAD_COLOR)
        pasted = {names[(f * 7 + slot) % len(names)] for slot in range(7)}
        best = None
        for name in names:
            if name in pasted:
                continue
            score, rect = oracle(frame, tpls[name])
            if best is None or score < best[1]:
                best = (name, score, rect)
        name, score, rect = best
        threshold = round(min(0.995, max(0.8, score + 0.04)), 3)
        assert score < threshold, (score, threshold)
        fixtures.append({
            "id": f"neg_f{f:02d}_{name.split('/')[-1].replace('.png', '')[:24]}",
            "kind": "negative_threshold",
            "frame": f"frames/frame_{f:02d}.png",
            "template": name,
            "roi": None,
            "threshold": threshold,
            "expected": {"score": score, "rect": rect, "matched": False},
        })

    # ---------- C. 6 ROI-scaled fixtures: 640×360 frame, ROI given in 1280×720 baseline coords ----------
    for f in range(6):
        w, h = BASELINE_W // 2, BASELINE_H // 2
        frame = make_bg(w, h, 100 + f)
        name = names[(f * 5 + 3) % len(names)]
        tpl = tpls[name]
        th, tw = tpl.shape[:2]
        x = int(rng.integers(60, w - tw - 60))
        y = int(rng.integers(50, h - th - 50))
        frame[y:y + th, x:x + tw] = tpl
        # ROI in small-frame pixels, clamped and even so baseline*0.5 is exact
        sx = max(0, (x - 48) // 2 * 2)
        sy = max(0, (y - 40) // 2 * 2)
        ex = min(w, (x + tw + 48 + 1) // 2 * 2)
        ey = min(h, (y + th + 40 + 1) // 2 * 2)
        roi_small = [sx, sy, ex - sx, ey - sy]
        roi_baseline = [v * 2 for v in roi_small]
        score, rect = oracle(frame, tpl, roi_small)
        frame_rel = f"frames/frame_small_{f:02d}.png"
        cv2.imwrite(os.path.join(args.out, frame_rel), frame)
        fixtures.append({
            "id": f"roi_f{f:02d}_{name.split('/')[-1].replace('.png', '')[:24]}",
            "kind": "roi_scaled",
            "frame": frame_rel,
            "template": name,
            "roi": roi_baseline,
            "threshold": 0.8,
            "expected": {"score": score, "rect": rect, "matched": score >= 0.8},
        })

    manifest = {
        "schema_version": 1,
        "generator": "tools/gen_template_fixtures.py",
        "cv2_version": cv2.__version__,
        "numpy_version": np.__version__,
        "method": "TM_CCOEFF_NORMED",
        "seed": SEED,
        "tolerance": TOLERANCE,
        "baseline": [BASELINE_W, BASELINE_H],
        "templates": TEMPLATES,
        "fixture_count": len(fixtures),
        "fixtures": fixtures,
    }
    with open(os.path.join(args.out, "manifest.json"), "w", encoding="utf-8") as fh:
        json.dump(manifest, fh, ensure_ascii=False, indent=2)
    total_bytes = sum(
        os.path.getsize(os.path.join(dp, fn))
        for dp, _, fns in os.walk(args.out)
        for fn in fns
    )
    print(f"fixtures={len(fixtures)} files_bytes={total_bytes} cv2={cv2.__version__}")


if __name__ == "__main__":
    main()