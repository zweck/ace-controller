/**
 * ACE Chromatic Louver Prism Engine (60fps Canvas Renderer)
 * Recreates the exact translucent overlapping vertical optical louver silhouette
 * and crimson -> amber -> solar -> cyan -> indigo spectrum, driven live by
 * real-time voice FFT / TTS envelopes and agent loop state.
 */

const STATE_PROFILES = {
  idle: {
    aura: [84, 240, 242, 0.12],
    secondary: [255, 146, 51, 0.06],
    core: [84, 242, 245],
    floorRms: 0.06,
    bloom: 0.5,
  },
  listening: {
    aura: [84, 240, 242, 0.21],
    secondary: [255, 146, 51, 0.08],
    core: [76, 248, 250],
    floorRms: 0.07,
    bloom: 0.58,
  },
  thinking: {
    aura: [102, 236, 248, 0.17],
    secondary: [255, 158, 66, 0.08],
    core: [104, 238, 255],
    floorRms: 0.18,
    bloom: 0.56,
  },
  speaking: {
    aura: [94, 244, 244, 0.19],
    secondary: [255, 138, 58, 0.1],
    core: [90, 246, 244],
    floorRms: 0.38,
    bloom: 0.62,
  },
  looping: {
    aura: [116, 224, 255, 0.17],
    secondary: [255, 148, 70, 0.08],
    core: [118, 230, 255],
    floorRms: 0.22,
    bloom: 0.58,
  },
  error: {
    aura: [255, 59, 56, 0.25],
    secondary: [255, 146, 51, 0.1],
    core: [255, 112, 92],
    floorRms: 0.1,
    bloom: 0.56,
  },
  needs_approval: {
    aura: [255, 96, 56, 0.24],
    secondary: [255, 176, 64, 0.11],
    core: [255, 172, 94],
    floorRms: 0.14,
    bloom: 0.56,
  },
};

function buildLouverOrder(count) {
  const order = new Int8Array(count);
  const mid = (count - 1) >> 1;
  let k = 0;
  for (let d = mid; d >= 0; d--) {
    if (d === 0) {
      order[k++] = mid;
    } else {
      order[k++] = mid - d;
      order[k++] = mid + d;
    }
  }
  return order;
}

export class PrismRenderer {
  constructor(canvas) {
    this.canvas = canvas;
    this.ctx = canvas.getContext("2d", { alpha: true });
    this.glow = document.createElement("canvas");
    this.glowCtx = this.glow.getContext("2d", { alpha: true });

    this.orderHero = buildLouverOrder(15);
    this.orderCompact = buildLouverOrder(9);
    this.louverCount = 15;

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

    // Smoothly lerped color & energy scalars (zero per-frame allocations)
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
    this.curFloorRms = init.floorRms;
    this.curBloom = init.bloom;
    this.colorTransitioning = false;

    this.reduce = matchMedia("(prefers-reduced-motion: reduce)");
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
    this.louverCount = nextW < 96 ? 9 : 15;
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
    for (let i = 0; i < 16; i++) {
      const center = 1 - Math.abs(i - 7.5) / 7.5;
      this.smoothSpectrum[i] = profile.floorRms * (0.45 + 0.55 * center);
    }
    this.draw();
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
    this.draw();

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

    // Smooth pointer tilt (neutralized in compact header badge)
    const wantTiltX = this.isCompact() ? 0 : this.targetTiltX;
    const wantTiltY = this.isCompact() ? 0 : this.targetTiltY;
    this.tiltX += (wantTiltX - this.tiltX) * tiltAlpha;
    this.tiltY += (wantTiltY - this.tiltY) * tiltAlpha;
    if (Math.abs(wantTiltX - this.tiltX) < 0.001) this.tiltX = wantTiltX;
    if (Math.abs(wantTiltY - this.tiltY) < 0.001) this.tiltY = wantTiltY;

    // Tap chromatic ripple decay
    if (this.tapEnergy > 0.004) {
      this.tapAge += dt;
      this.tapEnergy *= Math.exp(-3.6 * dt);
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
    const sweepCenter = 7.5 + Math.sin(t * 2.8) * 5.2;

    for (let i = 0; i < 16; i++) {
      let target = this.targetSpectrum[i];
      if (isSpeaking) {
        const vocal =
          0.28 + 0.34 * Math.abs(Math.sin(t * 7.2 + i * 0.55) * Math.cos(t * 3.1 - i * 0.3));
        target = Math.max(target, vocal);
      } else if (isLooping) {
        const s = 0.5 + 0.5 * Math.sin(t * 3.2 - Math.abs(i - 7.5) * 0.52);
        const wave = 0.18 + 0.24 * s * s;
        target = Math.max(target, wave);
      } else if (isThinking) {
        const d = (i - sweepCenter) / 2.6;
        const sweep = 0.15 + 0.25 * Math.exp(-(d * d));
        target = Math.max(target, sweep);
      } else if (isAlert) {
        const pulse = 0.1 + 0.12 * (0.5 + 0.5 * Math.sin(t * 3.6 - Math.abs(i - 7.5) * 0.35));
        target = Math.max(target, pulse);
      } else if (!isListening) {
        let idle = 0.05 + 0.04 * Math.sin(t * 1.4 + i * 0.45);
        if (this.workingMix > 0.01) {
          const d = (i - sweepCenter) / 2.6;
          const workSweep = 0.15 + 0.25 * Math.exp(-(d * d));
          idle += (workSweep - idle) * this.workingMix;
        }
        if (this.swarmMix > 0.01 && !this.isCompact()) {
          const sh = 0.5 + 0.5 * Math.sin(t * 2.9 - i * 0.58) * Math.cos(t * 1.9 + i * 0.37);
          idle = Math.max(idle, (0.08 + 0.11 * sh * sh) * this.swarmMix);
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

  draw() {
    const w = this.w;
    const h = this.h;
    if (w <= 0 || h <= 0 || this.canvas.width === 0 || this.canvas.height === 0) return;

    const ctx = this.ctx;
    ctx.clearRect(0, 0, w, h);

    const cx = w * 0.5 + this.tiltX * w * 0.012;
    const cy = h * 0.5 + this.tiltY * h * 0.008;
    const baseHeight = h * 0.77;
    const baseWidth = Math.min(w * 0.78, baseHeight * 0.76);
    const compact = this.isCompact();
    const order = compact ? this.orderCompact : this.orderHero;
    const n = order.length;
    const mid = (n - 1) * 0.5;
    const invSpan = 1 / (n - 1);

    const auraR = Math.round(this.curAuraR);
    const auraG = Math.round(this.curAuraG);
    const auraB = Math.round(this.curAuraB);
    const secR = Math.round(this.curSecR);
    const secG = Math.round(this.curSecG);
    const secB = Math.round(this.curSecB);
    const coreR = Math.round(this.curCoreR);
    const coreG = Math.round(this.curCoreG);
    const coreB = Math.round(this.curCoreB);

    const workingMix = this.workingMix;
    const swarmMix = this.swarmMix;
    const swarmActive = swarmMix > 0.01;
    const tapEnergy = this.tapEnergy;
    const tapActive = tapEnergy > 0.004;
    const tapOrigin = this.tapOrigin;
    const waveFront = this.tapAge * 1.85;
    const t = this.time;

    // Subtle atmospheric radial aura behind the prism
    const aura = ctx.createRadialGradient(cx, cy, Math.min(12, baseWidth * 0.1), cx, cy, baseHeight * 0.58);
    const auraAlpha = Math.min(0.42, this.curAuraA + workingMix * 0.05 + tapEnergy * 0.06 + swarmMix * 0.03);
    const secAlpha = Math.min(0.24, this.curSecA + workingMix * 0.025);
    aura.addColorStop(0, `rgba(${auraR}, ${auraG}, ${auraB}, ${auraAlpha.toFixed(3)})`);
    aura.addColorStop(0.58, `rgba(${secR}, ${secG}, ${secB}, ${secAlpha.toFixed(3)})`);
    aura.addColorStop(1, "rgba(27, 27, 35, 0)");
    ctx.fillStyle = aura;
    ctx.fillRect(0, 0, w, h);

    // Warm and cool light spills extend past the glass before the panes are composited.
    const spillRadius = baseWidth * 0.7;
    const warmSpillA = Math.min(0.62, 0.46 + tapEnergy * 0.06);
    const coolSpillA = Math.min(0.66, 0.46 + workingMix * 0.08 + swarmMix * 0.05 + tapEnergy * 0.06);
    const coolRgb = `${coreR},${coreG},${coreB}`;

    for (let side = -1; side <= 1; side += 2) {
      // Warm amber-coral spill
      ctx.save();
      ctx.translate(cx, cy + side * baseHeight * 0.31);
      ctx.scale(1, 0.64);
      const warmBloom = ctx.createRadialGradient(0, 0, 0, 0, 0, spillRadius);
      warmBloom.addColorStop(0, `rgba(255,113,60,${warmSpillA.toFixed(3)})`);
      warmBloom.addColorStop(0.55, "rgba(255,113,60,.13)");
      warmBloom.addColorStop(1, "rgba(255,113,60,0)");
      ctx.fillStyle = warmBloom;
      ctx.fillRect(-spillRadius, -spillRadius, spillRadius * 2, spillRadius * 2);
      ctx.restore();

      // Cool cyan / core spill
      ctx.save();
      ctx.translate(cx, cy + side * baseHeight * 0.145);
      ctx.scale(1, 0.64);
      const coolBloom = ctx.createRadialGradient(0, 0, 0, 0, 0, spillRadius);
      coolBloom.addColorStop(0, `rgba(${coolRgb},${coolSpillA.toFixed(3)})`);
      coolBloom.addColorStop(0.55, `rgba(${coolRgb},${(0.13 + workingMix * 0.03).toFixed(3)})`);
      coolBloom.addColorStop(1, `rgba(${coolRgb},0)`);
      ctx.fillStyle = coolBloom;
      ctx.fillRect(-spillRadius, -spillRadius, spillRadius * 2, spillRadius * 2);
      ctx.restore();
    }

    const louverW = (baseWidth / (n * 0.64)) * 1.15;
    const stepX = (baseWidth - louverW) / (n - 1);
    const strokeW = compact ? 0.75 : 1;
    const edgeSolarB = Math.round(235 - swarmMix * 28);
    const edgeCyanR = Math.round(140 - swarmMix * 32);
    const edgeCyanG = Math.round(240 + swarmMix * 14);

    // Draw outer louvers first, stepping inward toward the central luminous core
    for (let o = 0; o < n; o++) {
      const idx = order[o];
      const distNorm = Math.abs(idx - mid) / mid; // 0 at center, 1 at outer edge
      const normX = idx * invSpan;
      const bandIdx = Math.min(15, Math.floor((idx / n) * 16));
      const energy = this.smoothSpectrum[bandIdx];

      let tapBoost = 0;
      let tapPush = 0;
      if (tapActive) {
        const delta = Math.abs(normX - tapOrigin) - waveFront;
        tapBoost = tapEnergy * Math.exp(-(delta * delta) / 0.022);
        tapPush = (normX - tapOrigin) * tapBoost;
      }

      let shimmer = 0;
      if (swarmActive) {
        const pA = Math.sin(t * 3.8 - normX * 6.8);
        const pB = Math.sin(t * 2.3 + normX * 9.4 + 1.1);
        shimmer = (0.5 + 0.5 * (pA * 0.62 + pB * 0.38)) * swarmMix;
      }

      // Hourglass optical taper: outer echo ribbons sit slightly wider & softer,
      // while central core ribbons gleam bright with solar-cyan waist
      const breathe = Math.sin(t * 1.65 - distNorm * 2.1) * 0.018;
      const dynamicStretch = (energy * 0.14 + this.smoothRms * 0.06) * (1.15 - distNorm * 0.55);
      const tapStretch = tapBoost * 0.135;
      const swarmStretch = swarmActive ? (shimmer - 0.5 * swarmMix) * 0.042 : 0;
      const ribbonH = baseHeight * (0.98 + breathe + dynamicStretch + tapStretch + swarmStretch);
      const ribbonW = louverW * (1.02 - distNorm * 0.08 + tapBoost * 0.04);

      const spreadBoost = 1 + this.smoothRms * 0.07 + tapEnergy * 0.03 + tapBoost * 0.05;
      const x = cx + (idx - mid) * stepX * spreadBoost + tapPush * stepX * 0.85 - ribbonW * 0.5;
      const y = cy - ribbonH * 0.5;

      // Smooth optical falloff across lateral echoes
      const edgeFade = Math.pow(1 - distNorm * 0.92, 1.35);
      const alpha = Math.max(
        0.06,
        Math.min(0.95, edgeFade * 0.88 + energy * 0.16 + tapBoost * 0.14 + shimmer * 0.08),
      );

      // Vertical chromatic gradient: symmetric crimson -> amber -> solar -> cyan -> deep indigo core
      const grad = ctx.createLinearGradient(x, y, x, y + ribbonH);
      const waistWidth = 0.09 + distNorm * 0.12;
      const cyanBand = Math.max(
        0.06,
        0.14 - distNorm * 0.06 + energy * 0.05 + shimmer * 0.032 + tapBoost * 0.03,
      );
      const solarBand = Math.max(0.08, 0.24 - distNorm * 0.1 + energy * 0.03);

      const coreAlpha = Math.max(0.04, (1 - distNorm * 0.95) * 0.95);
      const waistColor = `rgba(28, 41, 64, ${0.14 + (1 - distNorm) * 0.35})`;
      const cyanAlpha = Math.min(1, coreAlpha * (0.85 + energy * 0.25 + shimmer * 0.22 + tapBoost * 0.28));
      const cyanColor = `rgba(${coreR}, ${coreG}, ${coreB}, ${cyanAlpha})`;
      const solarColor = `rgba(255, 246, 138, ${Math.min(1, coreAlpha * (1.05 + shimmer * 0.12 + tapBoost * 0.15))})`;
      const amberColor = `rgba(255, 146, 51, ${Math.min(1, 0.22 + edgeFade * 0.72)})`;
      const crimsonColor = `rgba(255, 56, 52, ${Math.min(1, 0.18 + edgeFade * 0.78)})`;

      grad.addColorStop(0.0, crimsonColor);
      grad.addColorStop(0.11, amberColor);
      grad.addColorStop(Math.min(0.32, solarBand), solarColor);
      grad.addColorStop(Math.min(0.45, solarBand + cyanBand), cyanColor);
      grad.addColorStop(Math.max(0.46, 0.5 - waistWidth * 0.5), waistColor);
      grad.addColorStop(0.5, "rgba(25, 34, 52, 0.25)");
      grad.addColorStop(Math.min(0.54, 0.5 + waistWidth * 0.5), waistColor);
      grad.addColorStop(Math.max(0.55, 1 - (solarBand + cyanBand)), cyanColor);
      grad.addColorStop(Math.max(0.68, 1 - solarBand), solarColor);
      grad.addColorStop(0.89, amberColor);
      grad.addColorStop(1.0, crimsonColor);

      ctx.save();
      ctx.globalAlpha = alpha;
      ctx.globalCompositeOperation = distNorm < 0.35 ? "screen" : "source-over";

      const radius = ribbonW * 0.5;
      this.roundRectPath(ctx, x, y, ribbonW, ribbonH, radius);
      ctx.fillStyle = grad;
      ctx.fill();

      // Ultra-thin 1px luminous vertical specular edge hairline
      const edgeGrad = ctx.createLinearGradient(x, y, x, y + ribbonH);
      const spec = Math.min(
        0.92,
        (0.17 - distNorm * 0.12) * (0.85 + energy * 0.5) + tapBoost * 0.38 + shimmer * 0.18,
      );
      const edgeMidAlpha = Math.min(1, spec * (0.65 + swarmMix * 0.35 + tapBoost * 0.3));
      edgeGrad.addColorStop(0.0, `rgba(255, 180, 140, ${spec * 0.5})`);
      edgeGrad.addColorStop(0.24, `rgba(255, 255, ${edgeSolarB}, ${spec})`);
      edgeGrad.addColorStop(0.5, `rgba(${edgeCyanR}, ${edgeCyanG}, 255, ${edgeMidAlpha})`);
      edgeGrad.addColorStop(0.76, `rgba(255, 255, ${edgeSolarB}, ${spec})`);
      edgeGrad.addColorStop(1.0, `rgba(255, 180, 140, ${spec * 0.5})`);

      ctx.lineWidth = strokeW;
      ctx.strokeStyle = edgeGrad;
      ctx.stroke();
      ctx.restore();
    }

    // Composite the light at lower resolution for a diffuse bloom on mobile GPUs.
    const smallWidth = Math.max(12, Math.round(w / 9));
    const smallHeight = Math.max(12, Math.round(h / 9));
    if (this.glow.width !== smallWidth || this.glow.height !== smallHeight) {
      this.glow.width = smallWidth;
      this.glow.height = smallHeight;
    }
    this.glowCtx.clearRect(0, 0, smallWidth, smallHeight);
    this.glowCtx.drawImage(this.canvas, 0, 0, smallWidth, smallHeight);

    const bloomAlpha = Math.min(
      0.78,
      this.curBloom + workingMix * 0.15 + swarmMix * 0.04 + tapEnergy * 0.08,
    );
    ctx.save();
    ctx.globalAlpha = bloomAlpha;
    ctx.globalCompositeOperation = "screen";
    ctx.drawImage(this.glow, -w * 0.035, -h * 0.018, w * 1.07, h * 1.036);
    ctx.restore();
  }

  roundRectPath(ctx, x, y, w, h, r) {
    const rr = Math.min(r, w * 0.5, h * 0.5);
    ctx.beginPath();
    ctx.moveTo(x + rr, y);
    ctx.lineTo(x + w - rr, y);
    ctx.arcTo(x + w, y, x + w, y + rr, rr);
    ctx.lineTo(x + w, y + h - rr);
    ctx.arcTo(x + w, y + h, x + w - rr, y + h, rr);
    ctx.lineTo(x + rr, y + h);
    ctx.arcTo(x, y + h, x, y + h - rr, rr);
    ctx.lineTo(x, y + rr);
    ctx.arcTo(x, y, x + rr, y, rr);
    ctx.closePath();
  }
}
