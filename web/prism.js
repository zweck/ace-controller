/**
 * ACE Chorus Prism Engine (60fps Canvas Renderer)
 * Renders the ACE overlapping translucent hexagon mark ("Chorus") in dark and
 * light themes, driven live by voice FFT / TTS envelopes, pointer parallax,
 * tap ripples, and agent / swarm / loop state.
 */

const DESIGN_SIZE = 512;
const VIEW_SPAN = 420;
const COMPACT_SPAN = 356;
const HEX_RADIUS = 109.04;
const HEX_CORNER = 23.2;
const HEX_CORNER_FRAC = HEX_CORNER / HEX_RADIUS;
const HEX_HALF_W = HEX_RADIUS * (Math.sqrt(3) * 0.5);
const STROKE_BASE = 2.32;

// Exact equilateral offsets centered on the 3-hexagon mark's visual midpoint (256, 252.52).
const PLANES = [
  {
    ox: 0,
    oy: -45.24,
    dirX: 0,
    dirY: -1,
    depth: 0.85,
    tapAnchor: 0.5,
    phase: 0,
    bandStart: 5,
    bandEnd: 11,
    seqPhase: 0,
  },
  {
    ox: -52.24,
    oy: 45.24,
    dirX: -0.8660254,
    dirY: 0.5,
    depth: 1.1,
    tapAnchor: 0.2,
    phase: (2 * Math.PI) / 3,
    bandStart: 0,
    bandEnd: 5,
    seqPhase: (4 * Math.PI) / 3,
  },
  {
    ox: 52.24,
    oy: 45.24,
    dirX: 0.8660254,
    dirY: 0.5,
    depth: 1.25,
    tapAnchor: 0.8,
    phase: (4 * Math.PI) / 3,
    bandStart: 11,
    bandEnd: 16,
    seqPhase: (2 * Math.PI) / 3,
  },
];

// Palettes match web/icon.svg (dark) and web/prism-light.svg (light).
const PALETTES = {
  dark: {
    planes: [
      { start: [112, 227, 255, 0.86], end: [59, 136, 247, 0.66], glow: [96, 212, 255] },
      { start: [191, 174, 254, 0.86], end: [120, 100, 244, 0.66], glow: [168, 146, 252] },
      { start: [255, 195, 130, 0.88], end: [247, 120, 84, 0.72], glow: [255, 162, 106] },
    ],
    overlaps: [
      [204, 227, 255, 0.62], // 0 ∩ 1
      [226, 245, 242, 0.58], // 0 ∩ 2
      [246, 206, 232, 0.62], // 1 ∩ 2
    ],
    core: [255, 255, 255, 0.96],
    stroke: [255, 255, 255, 0.34],
  },
  light: {
    planes: [
      { start: [34, 166, 230, 0.9], end: [37, 99, 235, 0.84], glow: [37, 99, 235] },
      { start: [132, 108, 242, 0.9], end: [91, 66, 219, 0.84], glow: [114, 90, 234] },
      { start: [251, 153, 73, 0.92], end: [229, 90, 60, 0.86], glow: [244, 124, 68] },
    ],
    overlaps: [
      [86, 97, 230, 0.9], // 0 ∩ 1
      [77, 166, 189, 0.88], // 0 ∩ 2
      [199, 88, 156, 0.9], // 1 ∩ 2
    ],
    core: [255, 255, 255, 0.95],
    stroke: [255, 255, 255, 0.65],
  },
};

const STATE_PROFILES = {
  idle: {
    aura: [255, 255, 255, 0.11],
    secondary: [140, 200, 255, 0.04],
    core: [255, 255, 255],
    alertMix: 0,
    floorRms: 0.04,
    bloom: 0.16,
  },
  listening: {
    aura: [112, 227, 255, 0.22],
    secondary: [191, 174, 254, 0.08],
    core: [222, 248, 255],
    alertMix: 0,
    floorRms: 0.07,
    bloom: 0.25,
  },
  thinking: {
    aura: [132, 212, 255, 0.18],
    secondary: [191, 174, 254, 0.08],
    core: [236, 246, 255],
    alertMix: 0,
    floorRms: 0.14,
    bloom: 0.22,
  },
  speaking: {
    aura: [120, 232, 255, 0.22],
    secondary: [255, 195, 130, 0.1],
    core: [255, 255, 255],
    alertMix: 0,
    floorRms: 0.28,
    bloom: 0.28,
  },
  looping: {
    aura: [120, 218, 255, 0.18],
    secondary: [168, 152, 250, 0.08],
    core: [236, 248, 255],
    alertMix: 0,
    floorRms: 0.16,
    bloom: 0.22,
  },
  error: {
    aura: [255, 78, 72, 0.27],
    secondary: [255, 140, 92, 0.11],
    core: [255, 216, 210],
    alertMix: 1,
    floorRms: 0.09,
    bloom: 0.24,
  },
  needs_approval: {
    aura: [255, 148, 74, 0.26],
    secondary: [255, 195, 118, 0.11],
    core: [255, 234, 210],
    alertMix: 0.7,
    floorRms: 0.12,
    bloom: 0.24,
  },
};

function rgba(r, g, b, a) {
  return `rgba(${Math.round(r)}, ${Math.round(g)}, ${Math.round(b)}, ${Math.max(0, Math.min(1, a)).toFixed(3)})`;
}

function buildHexPath(hx, hy, radius, rot) {
  const path = new Path2D();
  const vx = new Float64Array(6);
  const vy = new Float64Array(6);
  for (let k = 0; k < 6; k++) {
    const angle = -Math.PI * 0.5 + rot + k * (Math.PI / 3);
    vx[k] = hx + radius * Math.cos(angle);
    vy[k] = hy + radius * Math.sin(angle);
  }
  for (let k = 0; k < 6; k++) {
    const prev = (k + 5) % 6;
    const next = (k + 1) % 6;
    const sx = vx[k] + (vx[prev] - vx[k]) * HEX_CORNER_FRAC;
    const sy = vy[k] + (vy[prev] - vy[k]) * HEX_CORNER_FRAC;
    const ex = vx[k] + (vx[next] - vx[k]) * HEX_CORNER_FRAC;
    const ey = vy[k] + (vy[next] - vy[k]) * HEX_CORNER_FRAC;
    if (k === 0) path.moveTo(sx, sy);
    else path.lineTo(sx, sy);
    path.quadraticCurveTo(vx[k], vy[k], ex, ey);
  }
  path.closePath();
  return path;
}

export class PrismRenderer {
  constructor(canvas) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d", { alpha: true });

    this.state = "idle";
    this.working = false;
    this.swarm = false;
    this.workingMix = 0;
    this.swarmMix = 0;

    this.targetSpectrum = new Float32Array(16);
    this.smoothSpectrum = new Float32Array(16);
    this.targetRms = 0;
    this.smoothRms = STATE_PROFILES.idle.floorRms;

    this.tiltX = 0;
    this.tiltY = 0;
    this.targetTiltX = 0;
    this.targetTiltY = 0;

    this.time = 0;
    this.speakingPulse = 0;
    this.tapOrigin = 0.5;
    this.tapEnergy = 0;
    this.tapAge = 0;

    // Smoothly lerped profile scalars (zero per-frame allocations)
    const init = STATE_PROFILES.idle;
    this.curAuraR = init.aura[0];
    this.curAuraG = init.aura[1];
    this.curAuraB = init.aura[2];
    this.curAuraA = init.aura[3];
    this.curSecR = init.secondary[0];
    this.curSecG = init.secondary[1];
    this.curSecB = init.secondary[2];
    this.curSecA = init.secondary[3];
    this.curCoreR = init.core[0];
    this.curCoreG = init.core[1];
    this.curCoreB = init.core[2];
    this.curAlertMix = init.alertMix;
    this.curFloorRms = init.floorRms;
    this.curBloom = init.bloom;
    this.colorTransitioning = false;

    this.reduce = matchMedia("(prefers-reduced-motion: reduce)");
    this.lightQuery = matchMedia("(prefers-color-scheme: light)");
    this.isLight = this.lightQuery.matches;
    this.lastFrame = 0;
    this.rafId = 0;
    this.visible = true;
    this.resizingSuspended = false;
    this.pendingResize = false;
    this.w = 360;
    this.h = 420;

    this._syncCanvasSize();

    this.ro = new ResizeObserver(() => {
      if (this.resizingSuspended) {
        this.pendingResize = true;
        return;
      }
      this.resize();
    });
    this.ro.observe(canvas);

    this.io = new IntersectionObserver(([entry]) => {
      if (!entry) return;
      this.visible = entry.isIntersecting;
      if (this.visible) this.wake();
      else this.cancelLoop();
    });
    this.io.observe(canvas);

    document.addEventListener("visibilitychange", () => {
      if (document.hidden) this.cancelLoop();
      else this.wake();
    });

    this.reduce.addEventListener?.("change", () => {
      if (this.reduce.matches) {
        this.cancelLoop();
        if (this.visible && !document.hidden) this.renderStaticFrame();
      } else {
        this.wake();
      }
    });

    this.lightQuery.addEventListener?.("change", () => {
      this.isLight = this.lightQuery.matches;
      if (!this.visible || document.hidden) return;
      if (this.reduce.matches) this.renderStaticFrame();
      else {
        this.draw();
        this.wake();
      }
    });

    window.addEventListener(
      "pointermove",
      (e) => {
        if (this.reduce.matches || !window.innerWidth || !window.innerHeight) return;
        this.targetTiltX = Math.max(-1, Math.min(1, (e.clientX / window.innerWidth - 0.5) * 2));
        this.targetTiltY = Math.max(-1, Math.min(1, (e.clientY / window.innerHeight - 0.5) * 2));
      },
      { passive: true },
    );

    const resetTilt = () => {
      this.targetTiltX = 0;
      this.targetTiltY = 0;
    };
    document.documentElement.addEventListener("pointerleave", resetTilt, { passive: true });
    window.addEventListener("pointerleave", resetTilt, { passive: true });
    window.addEventListener("pointercancel", resetTilt, { passive: true });
    window.addEventListener("blur", resetTilt, { passive: true });

    this.loop = this.loop.bind(this);
    this.wake();
  }

  _syncCanvasSize() {
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const rect = this.canvas.getBoundingClientRect();
    const nextW = rect.width || 360;
    const nextH = rect.height || 420;
    const pixelW = Math.max(1, Math.round(nextW * dpr));
    const pixelH = Math.max(1, Math.round(nextH * dpr));
    const changed = this.canvas.width !== pixelW || this.canvas.height !== pixelH;
    this.w = nextW;
    this.h = nextH;
    if (changed) {
      this.canvas.width = pixelW;
      this.canvas.height = pixelH;
    }
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    return changed;
  }

  resize() {
    const changed = this._syncCanvasSize();
    if (!changed) return;
    if (this.reduce.matches) {
      if (this.visible && !document.hidden) this.renderStaticFrame();
      return;
    }
    if (this.visible && !document.hidden) {
      this.draw();
      this.wake();
    }
  }

  setResizingSuspended(suspended) {
    const next = Boolean(suspended);
    if (this.resizingSuspended === next) return;
    this.resizingSuspended = next;
    if (!next && this.pendingResize) {
      this.pendingResize = false;
      this.resize();
    }
  }

  setState(nextState) {
    const next = nextState || "idle";
    if (this.state === next) return;
    this.state = next;
    this.colorTransitioning = true;
    this.wake();
  }

  setWorking(active) {
    const next = Boolean(active);
    if (this.working === next) return;
    this.working = next;
    this.colorTransitioning = true;
    this.wake();
  }

  setSwarm(active) {
    const next = Boolean(active);
    if (this.swarm === next) return;
    this.swarm = next;
    this.wake();
  }

  triggerTap(normX = 0.5) {
    if (this.reduce.matches) return;
    this.tapOrigin = Math.max(0, Math.min(1, Number.isFinite(normX) ? normX : 0.5));
    this.tapEnergy = 1;
    this.tapAge = 0;
    this.wake();
  }

  pushSpectrum(bands, rms) {
    let hasEnergy = false;
    if (bands) {
      for (let i = 0; i < 16; i++) {
        const v = Math.max(0, Math.min(1, bands[i] || 0));
        this.targetSpectrum[i] = v;
        if (v > 0.01) hasEnergy = true;
      }
    }
    const r = Math.max(0, Math.min(1, rms || 0));
    this.targetRms = r;
    if ((r > 0.01 || hasEnergy) && !this.reduce.matches) {
      this.wake();
    }
  }

  triggerSpeakingBurst(active) {
    const next = active ? 1 : 0;
    if (this.speakingPulse === next) return;
    this.speakingPulse = next;
    this.colorTransitioning = true;
    this.wake();
  }

  isCompact() {
    return this.w < 96;
  }

  getActiveProfile() {
    if (this.speakingPulse > 0.1 && this.state !== "error" && this.state !== "needs_approval") {
      return STATE_PROFILES.speaking;
    }
    if (this.state === "idle" && this.working) {
      return STATE_PROFILES.thinking;
    }
    return STATE_PROFILES[this.state] || STATE_PROFILES.idle;
  }

  isSettled() {
    if (
      this.state !== "idle" ||
      this.speakingPulse > 0.05 ||
      this.working ||
      this.workingMix > 0.005 ||
      Math.abs(this.swarmMix - Number(this.swarm)) > 0.005 ||
      this.tapEnergy > 0.004 ||
      this.colorTransitioning ||
      this.targetRms > 0.008 ||
      Math.abs(this.smoothRms - this.curFloorRms) > 0.008
    ) {
      return false;
    }
    for (let i = 0; i < 16; i++) {
      if (this.targetSpectrum[i] > 0.01 || this.smoothSpectrum[i] > 0.105) return false;
    }
    return true;
  }

  getFrameInterval() {
    if (this.isCompact()) return 66;
    if (
      this.state === "listening" ||
      this.state === "speaking" ||
      this.speakingPulse > 0.05 ||
      this.tapEnergy > 0.004 ||
      this.colorTransitioning ||
      this.targetRms > 0.04
    ) {
      return 16;
    }
    if (
      this.state === "thinking" ||
      this.state === "looping" ||
      this.state === "error" ||
      this.state === "needs_approval" ||
      this.working ||
      this.workingMix > 0.01 ||
      this.swarm ||
      this.swarmMix > 0.01
    ) {
      return 33;
    }
    return 50;
  }

  cancelLoop() {
    if (this.rafId) {
      cancelAnimationFrame(this.rafId);
      this.rafId = 0;
    }
  }

  wake() {
    if (document.hidden || !this.visible) {
      this.cancelLoop();
      return;
    }
    if (this.reduce.matches) {
      this.cancelLoop();
      this.renderStaticFrame();
      return;
    }
    if (this.rafId) return;
    this.lastFrame = 0;
    this.rafId = requestAnimationFrame(this.loop);
  }

  renderStaticFrame() {
    const profile = this.getActiveProfile();
    this.curAuraR = profile.aura[0];
    this.curAuraG = profile.aura[1];
    this.curAuraB = profile.aura[2];
    this.curAuraA = profile.aura[3];
    this.curSecR = profile.secondary[0];
    this.curSecG = profile.secondary[1];
    this.curSecB = profile.secondary[2];
    this.curSecA = profile.secondary[3];
    this.curCoreR = profile.core[0];
    this.curCoreG = profile.core[1];
    this.curCoreB = profile.core[2];
    this.curAlertMix = profile.alertMix;
    this.curFloorRms = profile.floorRms;
    this.curBloom = profile.bloom;
    this.colorTransitioning = false;
    this.workingMix = this.working ? 1 : 0;
    this.swarmMix = this.swarm ? 1 : 0;
    this.tapEnergy = 0;
    this.tapAge = 0;
    this.tiltX = 0;
    this.tiltY = 0;
    this.targetTiltX = 0;
    this.targetTiltY = 0;
    this.time = 0;
    this.smoothRms = profile.floorRms;
    this.smoothSpectrum.fill(0);
    this.draw(true);
  }

  loop(ts) {
    this.rafId = 0;
    if (document.hidden || !this.visible) return;
    if (this.reduce.matches) {
      this.renderStaticFrame();
      return;
    }

    const interval = this.getFrameInterval();
    if (this.lastFrame > 0 && ts - this.lastFrame < interval - 2) {
      this.rafId = requestAnimationFrame(this.loop);
      return;
    }

    const dt =
      this.lastFrame > 0 ? Math.min(0.05, Math.max(0.001, (ts - this.lastFrame) * 0.001)) : 0.016;
    this.lastFrame = ts;
    this.time += dt;

    this.stepPhysics(dt);
    this.draw(false);

    if (this.isCompact() && this.isSettled()) return;

    this.rafId = requestAnimationFrame(this.loop);
  }

  stepPhysics(dt) {
    const t = this.time;
    const profile = this.getActiveProfile();

    const specAlpha = 1 - Math.exp(-10.5 * dt);
    const rmsAlpha = 1 - Math.exp(-7.5 * dt);
    const tiltAlpha = 1 - Math.exp(-9.0 * dt);
    const colorAlpha = 1 - Math.exp(-6.5 * dt);
    const mixAlpha = 1 - Math.exp(-5.5 * dt);
    const targetDecay = Math.exp(-3.2 * dt);

    // Smooth dt-independent profile & color blending
    const dAuraR = profile.aura[0] - this.curAuraR;
    const dAuraG = profile.aura[1] - this.curAuraG;
    const dAuraB = profile.aura[2] - this.curAuraB;
    const dAuraA = profile.aura[3] - this.curAuraA;
    const dSecR = profile.secondary[0] - this.curSecR;
    const dSecG = profile.secondary[1] - this.curSecG;
    const dSecB = profile.secondary[2] - this.curSecB;
    const dSecA = profile.secondary[3] - this.curSecA;
    const dCoreR = profile.core[0] - this.curCoreR;
    const dCoreG = profile.core[1] - this.curCoreG;
    const dCoreB = profile.core[2] - this.curCoreB;
    const dAlert = profile.alertMix - this.curAlertMix;
    const dFloor = profile.floorRms - this.curFloorRms;
    const dBloom = profile.bloom - this.curBloom;

    const moving =
      Math.abs(dAuraR) > 0.6 ||
      Math.abs(dAuraG) > 0.6 ||
      Math.abs(dAuraB) > 0.6 ||
      Math.abs(dAuraA) > 0.003 ||
      Math.abs(dSecR) > 0.6 ||
      Math.abs(dSecG) > 0.6 ||
      Math.abs(dSecB) > 0.6 ||
      Math.abs(dSecA) > 0.003 ||
      Math.abs(dCoreR) > 0.6 ||
      Math.abs(dCoreG) > 0.6 ||
      Math.abs(dCoreB) > 0.6 ||
      Math.abs(dAlert) > 0.003 ||
      Math.abs(dFloor) > 0.003 ||
      Math.abs(dBloom) > 0.003;

    if (moving) {
      this.curAuraR += dAuraR * colorAlpha;
      this.curAuraG += dAuraG * colorAlpha;
      this.curAuraB += dAuraB * colorAlpha;
      this.curAuraA += dAuraA * colorAlpha;
      this.curSecR += dSecR * colorAlpha;
      this.curSecG += dSecG * colorAlpha;
      this.curSecB += dSecB * colorAlpha;
      this.curSecA += dSecA * colorAlpha;
      this.curCoreR += dCoreR * colorAlpha;
      this.curCoreG += dCoreG * colorAlpha;
      this.curCoreB += dCoreB * colorAlpha;
      this.curAlertMix += dAlert * colorAlpha;
      this.curFloorRms += dFloor * colorAlpha;
      this.curBloom += dBloom * colorAlpha;
      this.colorTransitioning = true;
    } else {
      this.curAuraR = profile.aura[0];
      this.curAuraG = profile.aura[1];
      this.curAuraB = profile.aura[2];
      this.curAuraA = profile.aura[3];
      this.curSecR = profile.secondary[0];
      this.curSecG = profile.secondary[1];
      this.curSecB = profile.secondary[2];
      this.curSecA = profile.secondary[3];
      this.curCoreR = profile.core[0];
      this.curCoreG = profile.core[1];
      this.curCoreB = profile.core[2];
      this.curAlertMix = profile.alertMix;
      this.curFloorRms = profile.floorRms;
      this.curBloom = profile.bloom;
      this.colorTransitioning = false;
    }

    // Working & Swarm blend mixes
    const workingTarget = this.working ? 1 : 0;
    if (Math.abs(workingTarget - this.workingMix) > 0.002) {
      this.workingMix += (workingTarget - this.workingMix) * mixAlpha;
    } else {
      this.workingMix = workingTarget;
    }

    const swarmTarget = this.swarm ? 1 : 0;
    if (Math.abs(swarmTarget - this.swarmMix) > 0.002) {
      this.swarmMix += (swarmTarget - this.swarmMix) * mixAlpha;
    } else {
      this.swarmMix = swarmTarget;
    }

    // Smooth pointer tilt (neutralized in compact badge)
    const wantTiltX = this.isCompact() ? 0 : this.targetTiltX;
    const wantTiltY = this.isCompact() ? 0 : this.targetTiltY;
    this.tiltX += (wantTiltX - this.tiltX) * tiltAlpha;
    this.tiltY += (wantTiltY - this.tiltY) * tiltAlpha;
    if (Math.abs(wantTiltX - this.tiltX) < 0.001) this.tiltX = wantTiltX;
    if (Math.abs(wantTiltY - this.tiltY) < 0.001) this.tiltY = wantTiltY;

    // Tap ripple decay
    if (this.tapEnergy > 0.004) {
      this.tapAge += dt;
      this.tapEnergy *= Math.exp(-3.4 * dt);
      if (this.tapEnergy <= 0.004) this.tapEnergy = 0;
    } else {
      this.tapEnergy = 0;
    }

    // Spectrum smoothing
    const isSpeaking = this.state === "speaking" || this.speakingPulse > 0.1;
    const isLooping = this.state === "looping";
    const isThinking = this.state === "thinking";
    const isListening = this.state === "listening";
    const isAlert = this.state === "error" || this.state === "needs_approval";
    const sweepCenter = 7.5 + Math.sin(t * 2.6) * 5.2;

    for (let i = 0; i < 16; i++) {
      let target = this.targetSpectrum[i];
      if (isSpeaking) {
        const vocal =
          0.26 + 0.34 * Math.abs(Math.sin(t * 6.8 + i * 0.52) * Math.cos(t * 2.9 - i * 0.28));
        target = Math.max(target, vocal);
      } else if (isLooping) {
        const s = 0.5 + 0.5 * Math.sin(t * 3.0 - Math.abs(i - 7.5) * 0.5);
        const wave = 0.16 + 0.22 * s * s;
        target = Math.max(target, wave);
      } else if (isThinking) {
        const d = (i - sweepCenter) / 2.6;
        const sweep = 0.14 + 0.24 * Math.exp(-(d * d));
        target = Math.max(target, sweep);
      } else if (isAlert) {
        const pulse = 0.1 + 0.12 * (0.5 + 0.5 * Math.sin(t * 3.4 - Math.abs(i - 7.5) * 0.35));
        target = Math.max(target, pulse);
      } else if (!isListening) {
        let idle = 0.03 + 0.025 * Math.sin(t * 1.35 + i * 0.42);
        if (this.workingMix > 0.01) {
          const d = (i - sweepCenter) / 2.6;
          const workSweep = 0.14 + 0.24 * Math.exp(-(d * d));
          idle += (workSweep - idle) * this.workingMix;
        }
        if (this.swarmMix > 0.01 && !this.isCompact()) {
          const sh = 0.5 + 0.5 * Math.sin(t * 2.7 - i * 0.55) * Math.cos(t * 1.8 + i * 0.35);
          idle = Math.max(idle, (0.07 + 0.1 * sh * sh) * this.swarmMix);
        }
        target = Math.max(target, idle);
      }
      this.smoothSpectrum[i] += (target - this.smoothSpectrum[i]) * specAlpha;
      this.targetSpectrum[i] *= targetDecay;
      if (this.targetSpectrum[i] < 0.001) this.targetSpectrum[i] = 0;
    }

    const desiredRms = Math.max(this.targetRms, this.curFloorRms);
    this.smoothRms += (desiredRms - this.smoothRms) * rmsAlpha;
    if (Math.abs(desiredRms - this.smoothRms) < 0.001) this.smoothRms = desiredRms;
    this.targetRms *= targetDecay;
    if (this.targetRms < 0.001) this.targetRms = 0;
  }

  _planeEnergy(plane) {
    let sum = 0;
    const count = plane.bandEnd - plane.bandStart;
    for (let i = plane.bandStart; i < plane.bandEnd; i++) {
      sum += this.smoothSpectrum[i];
    }
    return count > 0 ? sum / count : 0;
  }

  draw(staticFrame = false) {
    const w = this.w;
    const h = this.h;
    if (w <= 0 || h <= 0 || this.canvas.width === 0 || this.canvas.height === 0) return;

    const ctx = this.ctx;
    ctx.clearRect(0, 0, w, h);

    const compact = this.isCompact();
    const isLight = this.isLight;
    const palette = isLight ? PALETTES.light : PALETTES.dark;
    const minDim = Math.min(w, h);
    const unit = minDim / (compact ? COMPACT_SPAN : VIEW_SPAN);

    const cx = w * 0.5;
    const cy = h * 0.5;
    const t = staticFrame ? 0 : this.time;
    const workingMix = staticFrame ? 0 : Math.max(this.workingMix, this.state === "thinking" ? 1 : 0);
    const swarmMix = staticFrame ? 0 : this.swarmMix;
    const loopMix = !staticFrame && this.state === "looping" ? 1 : 0;
    const tapEnergy = staticFrame ? 0 : this.tapEnergy;
    const tapActive = tapEnergy > 0.004;
    const rmsDelta = staticFrame ? 0 : Math.max(0, this.smoothRms - STATE_PROFILES.idle.floorRms);
    const activeMotion = staticFrame ? 0 : 1;

    // 1. Subtle atmospheric radial aura behind the mark (matches ch-aura in icon.svg).
    const auraRadius = Math.min(minDim * 0.49, 224 * unit * (1 + rmsDelta * 0.14 + tapEnergy * 0.08));
    const auraX = cx + this.tiltX * 5 * unit;
    const auraY = cy + this.tiltY * 4 * unit;
    const aura = ctx.createRadialGradient(auraX, auraY, 0, auraX, auraY, auraRadius);
    if (isLight) {
      const alertAura = this.curAlertMix;
      const aR = 37 + (this.curAuraR - 37) * alertAura;
      const aG = 99 + (this.curAuraG - 99) * alertAura;
      const aB = 235 + (this.curAuraB - 235) * alertAura;
      const aAlpha = Math.min(
        0.16,
        0.045 + alertAura * 0.075 + rmsDelta * 0.08 + workingMix * 0.025 + tapEnergy * 0.05,
      );
      aura.addColorStop(0, rgba(aR, aG, aB, aAlpha));
      aura.addColorStop(0.55, rgba(132, 108, 242, aAlpha * 0.38));
      aura.addColorStop(1, rgba(aR, aG, aB, 0));
    } else {
      const auraAlpha = Math.min(
        0.34,
        this.curAuraA + workingMix * 0.03 + swarmMix * 0.025 + rmsDelta * 0.12 + tapEnergy * 0.06,
      );
      const secAlpha = Math.min(0.18, this.curSecA + workingMix * 0.02 + rmsDelta * 0.05);
      aura.addColorStop(0, rgba(this.curAuraR, this.curAuraG, this.curAuraB, auraAlpha));
      aura.addColorStop(0.52, rgba(this.curSecR, this.curSecG, this.curSecB, secAlpha));
      aura.addColorStop(1, "rgba(0, 0, 0, 0)");
    }
    ctx.fillStyle = aura;
    ctx.fillRect(0, 0, w, h);

    // 2. Compute animated geometry for each of the 3 translucent hexagonal planes.
    const paths = new Array(3);
    const centers = new Array(3);
    const radii = new Float64Array(3);
    const glows = new Float64Array(3);

    const orbitAngle = loopMix ? Math.sin(t * 1.45) * 0.045 : 0;
    const cosOrb = Math.cos(orbitAngle);
    const sinOrb = Math.sin(orbitAngle);
    const alertPulse =
      !staticFrame && this.curAlertMix > 0.05 ? 0.5 + 0.5 * Math.sin(t * 4.2) : 0;

    for (let i = 0; i < 3; i++) {
      const p = PLANES[i];
      const energy = staticFrame ? 0 : this._planeEnergy(p);
      const voiceLift = Math.max(0, energy - 0.045);

      // Gentle breathing at idle; reactive expansion on voice, tap, working, and swarm.
      const breath = activeMotion * Math.sin(t * 1.55 + p.phase);
      const workWave =
        workingMix > 0.01 ? (0.5 + 0.5 * Math.sin(t * 3.1 - p.seqPhase)) * workingMix : 0;
      const swarmWave =
        swarmMix > 0.01 && !compact
          ? (0.5 + 0.5 * Math.sin(t * 2.8 + p.phase) * Math.cos(t * 1.9 - p.phase)) * swarmMix
          : 0;

      let tapBoost = 0;
      if (tapActive) {
        const dist = Math.abs(p.tapAnchor - this.tapOrigin);
        const wave = Math.max(0, this.tapAge * 2.4 - dist * 0.35);
        tapBoost = tapEnergy * Math.exp(-((wave - 0.18) * (wave - 0.18)) / 0.14);
      }

      // Base position rotated gently during looping
      const rx = p.ox * cosOrb - p.oy * sinOrb;
      const ry = p.ox * sinOrb + p.oy * cosOrb;

      // Radial displacement kept tight so the 3-way synthesis core stays lush and intact
      const radialPush =
        breath * 1.6 +
        voiceLift * 9.5 +
        rmsDelta * 5.0 +
        workWave * 2.4 +
        swarmWave * 2.6 +
        tapBoost * 6.5;

      // Parallax depth glide across the 3 frosted planes
      const px = this.tiltX * 6.5 * p.depth;
      const py = this.tiltY * 5.2 * p.depth;

      const hx = cx + (rx + p.dirX * radialPush + px) * unit;
      const hy = cy + (ry + p.dirY * radialPush + py) * unit;

      const scale =
        1 +
        breath * 0.009 +
        voiceLift * 0.068 +
        rmsDelta * 0.045 +
        workWave * 0.02 +
        swarmWave * 0.022 +
        tapBoost * 0.055 +
        alertPulse * this.curAlertMix * 0.015;

      const rot =
        orbitAngle * 0.7 +
        activeMotion * Math.sin(t * 1.1 + p.phase) * 0.008 +
        swarmWave * 0.014;

      const r = HEX_RADIUS * scale * unit;
      centers[i] = [hx, hy];
      radii[i] = r;
      glows[i] = Math.min(1, voiceLift * 0.8 + workWave * 0.55 + swarmWave * 0.5 + tapBoost * 0.9);
      paths[i] = buildHexPath(hx, hy, r, rot);
    }

    // Tight fill rectangle covering the mark for clipped overlap regions.
    const boxHalf = DESIGN_SIZE * 0.44 * unit;
    const bx = cx - boxHalf;
    const by = cy - boxHalf;
    const bSize = boxHalf * 2;

    // 3. Silky analytical plane radiance behind the frosted glass (zero downscale aliasing).
    if (!isLight) {
      const bloomScale = Math.min(
        1.5,
        this.curBloom / STATE_PROFILES.idle.bloom + workingMix * 0.25 + swarmMix * 0.18 + rmsDelta * 0.65,
      );
      for (let i = 0; i < 3; i++) {
        const [hx, hy] = centers[i];
        const glowColor = palette.planes[i].glow;
        const glowRadius = Math.min(minDim * 0.44, radii[i] * (1.58 + glows[i] * 0.2));
        const glowInner = Math.min(radii[i] * 0.18, glowRadius * 0.5);
        const glowAlpha = Math.min(0.24, (0.085 + glows[i] * 0.085) * bloomScale);
        const spill = ctx.createRadialGradient(hx, hy, glowInner, hx, hy, glowRadius);
        spill.addColorStop(0, rgba(glowColor[0], glowColor[1], glowColor[2], glowAlpha));
        spill.addColorStop(0.58, rgba(glowColor[0], glowColor[1], glowColor[2], glowAlpha * 0.28));
        spill.addColorStop(1, rgba(glowColor[0], glowColor[1], glowColor[2], 0));
        ctx.fillStyle = spill;
        ctx.fillRect(0, 0, w, h);
      }
    }

    // 4. Draw the 3 hexagonal agent planes (glacial blue, violet, coral amber).
    for (let i = 0; i < 3; i++) {
      const [hx, hy] = centers[i];
      const r = radii[i];
      const halfW = (r / HEX_RADIUS) * HEX_HALF_W;
      const grad = ctx.createLinearGradient(hx - 0.8 * halfW, hy - r, hx + 0.8 * halfW, hy + r);
      const spec = palette.planes[i];
      const alphaLift = glows[i] * (isLight ? 0.05 : 0.09);
      grad.addColorStop(0, rgba(spec.start[0], spec.start[1], spec.start[2], spec.start[3] + alphaLift));
      grad.addColorStop(1, rgba(spec.end[0], spec.end[1], spec.end[2], spec.end[3] + alphaLift));
      ctx.fillStyle = grad;
      ctx.fill(paths[i]);
    }

    // 5. Exact pairwise frosted overlaps via canvas clipping: (0∩1), (0∩2), (1∩2).
    const pairs = [
      [0, 1, 0],
      [0, 2, 1],
      [1, 2, 2],
    ];
    for (let k = 0; k < 3; k++) {
      const [a, b, idx] = pairs[k];
      const ov = palette.overlaps[idx];
      const boost = (glows[a] + glows[b]) * (isLight ? 0.03 : 0.06);
      ctx.save();
      ctx.clip(paths[a]);
      ctx.clip(paths[b]);
      ctx.fillStyle = rgba(ov[0], ov[1], ov[2], ov[3] + boost);
      ctx.fillRect(bx, by, bSize, bSize);
      ctx.restore();
    }

    // 6. Luminous shared synthesis core (0∩1∩2).
    const coreColor = palette.core;
    const coreMix = this.curAlertMix * 0.35;
    const coreR = coreColor[0] + (this.curCoreR - coreColor[0]) * coreMix;
    const coreG = coreColor[1] + (this.curCoreG - coreColor[1]) * coreMix;
    const coreB = coreColor[2] + (this.curCoreB - coreColor[2]) * coreMix;
    const coreA = Math.min(1, coreColor[3] + rmsDelta * 0.04 + tapEnergy * 0.04);

    ctx.save();
    ctx.clip(paths[0]);
    ctx.clip(paths[1]);
    ctx.clip(paths[2]);
    ctx.fillStyle = rgba(coreR, coreG, coreB, coreA);
    ctx.fillRect(bx, by, bSize, bSize);
    ctx.restore();

    // 7. Crisp frosted glass edges around each hexagon.
    const strokeWidth = Math.max(compact ? 0.85 : 1.0, STROKE_BASE * unit);
    ctx.lineWidth = strokeWidth;
    for (let i = 0; i < 3; i++) {
      const edgeAlpha = Math.min(
        0.92,
        palette.stroke[3] + glows[i] * (isLight ? 0.16 : 0.24) + alertPulse * this.curAlertMix * 0.16,
      );
      ctx.strokeStyle = rgba(palette.stroke[0], palette.stroke[1], palette.stroke[2], edgeAlpha);
      ctx.stroke(paths[i]);
    }

    // 8. Soft central luminous halo over the synthesis core during active dark-mode energy.
    if (!isLight) {
      const coreHaloA = Math.min(0.22, 0.04 + rmsDelta * 0.14 + workingMix * 0.04 + tapEnergy * 0.1);
      const coreHaloR = Math.min(minDim * 0.34, 118 * unit * (1 + rmsDelta * 0.22 + tapEnergy * 0.12));
      const coreHalo = ctx.createRadialGradient(cx, cy + 12 * unit, 0, cx, cy + 12 * unit, coreHaloR);
      coreHalo.addColorStop(0, rgba(this.curCoreR, this.curCoreG, this.curCoreB, coreHaloA));
      coreHalo.addColorStop(0.55, rgba(this.curCoreR, this.curCoreG, this.curCoreB, coreHaloA * 0.22));
      coreHalo.addColorStop(1, rgba(this.curCoreR, this.curCoreG, this.curCoreB, 0));
      ctx.save();
      ctx.globalCompositeOperation = "screen";
      ctx.fillStyle = coreHalo;
      ctx.fillRect(bx, by, bSize, bSize);
      ctx.restore();
    }

    // 9. Subtle expanding frosted ring on tap.
    if (tapActive && !compact) {
      const ringRadius = (128 + this.tapAge * 135) * unit;
      const ringAlpha = tapEnergy * (isLight ? 0.28 : 0.34);
      ctx.save();
      ctx.beginPath();
      ctx.arc(cx, cy, ringRadius, 0, Math.PI * 2);
      ctx.lineWidth = Math.max(1, 2.2 * unit);
      ctx.strokeStyle = isLight
        ? rgba(37, 99, 235, ringAlpha)
        : rgba(this.curAuraR, this.curAuraG, this.curAuraB, ringAlpha);
      ctx.stroke();
      ctx.restore();
    }
  }
}
