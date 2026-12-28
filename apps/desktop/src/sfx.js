// maa-rs desktop procedural WebAudio tactile micro-SFX (zero external audio files, lazy init).
(function () {
  "use strict";

  function isReducedMotion() {
    try {
      return !!window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches;
    } catch (_) {
      return false;
    }
  }

  let ctx = null;
  let enabled = true;
  try {
    const saved = localStorage.getItem("maa.uiSfx");
    if (saved === "0" || saved === "false") enabled = false;
  } catch (_) {
    // ignore storage failure
  }

  function isMuted() {
    if (!enabled || document.hidden) return true;
    return isReducedMotion();
  }

  function ensureCtx() {
    if (isMuted()) return null;
    try {
      const AC = window.AudioContext || window.webkitAudioContext;
      if (!AC) return null;
      if (!ctx) ctx = new AC();
      if (ctx.state === "suspended") ctx.resume().catch(() => {});
      return ctx;
    } catch (_) {
      return null;
    }
  }

  function playTone(c, opts) {
    try {
      const t0 = c.currentTime + (opts.delay || 0);
      const dur = opts.dur || 0.03;
      const osc = c.createOscillator();
      const gain = c.createGain();
      osc.type = opts.type || "triangle";
      osc.frequency.setValueAtTime(opts.freqStart, t0);
      if (opts.freqEnd && opts.freqEnd !== opts.freqStart) {
        osc.frequency.exponentialRampToValueAtTime(opts.freqEnd, t0 + dur);
      }
      gain.gain.setValueAtTime(0.0001, t0);
      gain.gain.linearRampToValueAtTime(opts.gain || 0.03, t0 + 0.003);
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
      osc.connect(gain);
      gain.connect(c.destination);
      osc.start(t0);
      osc.stop(t0 + dur + 0.005);
    } catch (_) {
      // ignore audio graph errors
    }
  }

  function playNoiseClick(c, delay, dur, freq, peakGain) {
    try {
      const t0 = c.currentTime + (delay || 0);
      const len = Math.max(1, Math.floor(c.sampleRate * dur));
      const buf = c.createBuffer(1, len, c.sampleRate);
      const ch = buf.getChannelData(0);
      for (let i = 0; i < len; i++) ch[i] = (Math.random() * 2 - 1) * (1 - i / len);
      const src = c.createBufferSource();
      src.buffer = buf;
      const bp = c.createBiquadFilter();
      bp.type = "bandpass";
      bp.frequency.setValueAtTime(freq, t0);
      bp.Q.setValueAtTime(2.2, t0);
      const gain = c.createGain();
      gain.gain.setValueAtTime(peakGain, t0);
      gain.gain.exponentialRampToValueAtTime(0.0001, t0 + dur);
      src.connect(bp);
      bp.connect(gain);
      gain.connect(c.destination);
      src.start(t0);
    } catch (_) {
      // ignore audio graph errors
    }
  }

  window.MaaSfx = {
    isEnabled() { return enabled; },
    setEnabled(next) {
      enabled = !!next;
      try {
        localStorage.setItem("maa.uiSfx", enabled ? "1" : "0");
      } catch (_) {
        // ignore storage failure
      }
      const btn = document.getElementById("btn-sfx-toggle");
      if (btn) btn.setAttribute("aria-pressed", enabled ? "true" : "false");
    },
    playSwitch() {
      const c = ensureCtx();
      if (!c) return;
      playNoiseClick(c, 0, 0.018, 2200, 0.055);
      playTone(c, { type: "triangle", freqStart: 720, freqEnd: 480, dur: 0.022, gain: 0.045 });
    },
    playBayChoreography() {
      const c = ensureCtx();
      if (!c) return;
      const beats = [
        [0.12, 175, 95],
        [0.175, 210, 115],
        [0.23, 250, 140],
      ];
      for (const [delay, f0, f1] of beats) {
        playTone(c, { type: "triangle", delay, freqStart: f0, freqEnd: f1, dur: 0.028, gain: 0.032 });
        playTone(c, { type: "square", delay, freqStart: 1800, freqEnd: 1800, dur: 0.008, gain: 0.014 });
      }
    },
    playArm() {
      const c = ensureCtx();
      if (!c) return;
      playTone(c, { type: "triangle", delay: 0, freqStart: 640, freqEnd: 640, dur: 0.035, gain: 0.035 });
      playTone(c, { type: "triangle", delay: 0.055, freqStart: 960, freqEnd: 960, dur: 0.035, gain: 0.035 });
    },
    playHandshake() {
      const c = ensureCtx();
      if (!c) return;
      playTone(c, { type: "sine", delay: 0, freqStart: 880, freqEnd: 880, dur: 0.15, gain: 0.032 });
      playTone(c, { type: "sine", delay: 0.07, freqStart: 1318.5, freqEnd: 1318.5, dur: 0.15, gain: 0.032 });
    },
  };
})();
