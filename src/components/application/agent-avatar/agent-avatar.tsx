"use client";

import { useEffect, useRef } from "react";
import { advanceAttention, createAttention, type AttentionState } from "./attention";
import { advanceBlink, createBlink, type BlinkState } from "./blink";
import type { ShapeMorph } from "./shape-morph";
import { drawFold } from "./fold";
import { entrancePose, ENTRANCE_SECONDS } from "./entrance";
import { workingPose, WORKING_SECONDS } from "./working";
import type { AvatarConfig } from "./model";
import { drawFace, drawSleepMarks, easeFace, expressionRig, faceAtSize, gazeAngles, type FaceRig } from "./face";
import { subscribeFrame } from "./frame-loop";
import { advanceWander, createWander, type WanderState } from "./wander";

const TAU = Math.PI * 2;
let noise: HTMLCanvasElement | null = null;

function grainTile() {
  if (noise) return noise;
  noise = document.createElement("canvas");
  noise.width = noise.height = 192;
  const ctx = noise.getContext("2d")!;
  const pixels = ctx.createImageData(192, 192);
  let seed = 713;
  for (let i = 0; i < pixels.data.length; i += 4) {
    seed = (Math.imul(seed, 1664525) + 1013904223) >>> 0;
    pixels.data[i] = pixels.data[i + 1] = pixels.data[i + 2] = seed >>> 24;
    pixels.data[i + 3] = 255;
  }
  ctx.putImageData(pixels, 0, 0);
  return noise;
}

function silhouette(c: AvatarConfig, phase: number) {
  const path = new Path2D();
  if (c.family === "alien") {
    const sx = c.alienShape === "round" ? 1.06 : c.alienShape === "long" ? .86 : 1;
    const sy = c.alienShape === "round" ? .92 : c.alienShape === "long" ? 1.03 : 1;
    path.moveTo(0, -86 * sy);
    path.bezierCurveTo(49 * sx, -88 * sy, 87 * sx, -61 * sy, 82 * sx, -20 * sy);
    path.bezierCurveTo(80 * sx, 18 * sy, 47 * sx, 52 * sy, 17 * sx, 80 * sy);
    path.quadraticCurveTo(0, 96 * sy, -17 * sx, 80 * sy);
    path.bezierCurveTo(-47 * sx, 52 * sy, -80 * sx, 18 * sy, -82 * sx, -20 * sy);
    path.bezierCurveTo(-87 * sx, -61 * sy, -49 * sx, -88 * sy, 0, -86 * sy);
    path.closePath();
  } else if (c.shape === "squircle") {
    path.moveTo(-50, -82); path.bezierCurveTo(-80, -82, -82, -65, -82, -40);
    path.lineTo(-82, 45); path.bezierCurveTo(-82, 76, -70, 82, -42, 82);
    path.lineTo(45, 82); path.bezierCurveTo(78, 82, 82, 67, 82, 40);
    path.lineTo(82, -43); path.bezierCurveTo(82, -75, 70, -82, 42, -82); path.closePath();
  } else if (c.shape === "triangle") {
    path.moveTo(-15, -78); path.quadraticCurveTo(0, -103, 16, -77);
    path.lineTo(84, 52); path.quadraticCurveTo(100, 80, 67, 82);
    path.lineTo(-68, 82); path.quadraticCurveTo(-100, 80, -84, 53); path.closePath();
  } else {
    for (let i = 0; i <= 180; i++) {
      const a = i / 180 * TAU;
      let radius = 83;
      if (c.shape === "pebble") radius += 7 * Math.sin(a * 3 + .7 + Math.sin(phase) * c.motion / 350) + 4 * Math.cos(a * 2 - 1);
      if (c.shape === "flower") radius += 10 * Math.cos(a * 5 + .5);
      if (c.shape === "diamond") radius = 83 / (Math.pow(Math.abs(Math.cos(a)), 1.35) + Math.pow(Math.abs(Math.sin(a)), 1.35)) ** (1 / 1.35);
      const x = Math.cos(a) * radius, y = Math.sin(a) * radius;
      if (i === 0) path.moveTo(x, y); else path.lineTo(x, y);
    }
    path.closePath();
  }
  return path;
}

function applyEntrance(ctx: CanvasRenderingContext2D, c: AvatarConfig, phase: number, rig: FaceRig, entranceSeconds: number) {
  const entrance = entrancePose(entranceSeconds);
  const entrySide = c.family === "fold" && c.foldDirection === "left" ? -1 : 1;
  ctx.translate(100 + entrance.x * entrySide, 100 + entrance.y);
  ctx.rotate(entrance.rotation * entrySide);
  ctx.scale(entrance.scaleX, entrance.scaleY);
  ctx.globalAlpha = entrance.opacity;
  ctx.translate(-100, -100);
  ctx.translate(100 + Math.sin(phase * 23) * rig.tremble * c.motion / 28, 100 + Math.sin(phase) * c.motion / 28 - Math.cos(phase * 2) * rig.bounce * c.motion / 12);
  ctx.rotate(Math.sin(phase) * c.motion / 2400);
  const breath = 1 + Math.sin(phase) * c.motion / 4000;
  ctx.scale(breath, breath);
  return { entrance, entrySide };
}

function ribbonPath(c: AvatarConfig, phase: number, drift: number, width: number, i: number) {
  const p = new Path2D();
  for (let side = 0; side < 2; side++) {
    for (let j = 0; j <= 50; j++) {
      const y = (side === 0 ? j : 50 - j) / 50 * 320 - 160;
      const bend = c.material === "prism" ? Math.abs(y) * .75 : Math.sin(y / 54 + Math.sin(phase) * drift) * 34;
      const x = -120 + (i + side) * width + bend;
      if (side === 0 && j === 0) p.moveTo(x, y); else p.lineTo(x, y);
    }
  }
  p.closePath();
  return p;
}

function drawBackground(ctx: CanvasRenderingContext2D, c: AvatarConfig, phase: number, size: number) {
  ctx.save(); ctx.clip(silhouette(c, phase));
  const color = (offset: number, light: number, alpha = 1) => `hsla(${c.hue + offset},${c.saturation}%,${light}%,${alpha})`;
  ctx.fillStyle = color(0, c.material === "solid" ? 55 : 58);
  ctx.fillRect(-110, -110, 220, 220);
  const drift = c.motion / 100;
  if (c.material === "mist") {
    for (let i = 0; i < c.complexity + 3; i++) {
      const a = i * 2.399 + c.seed;
      const x = Math.cos(a + Math.sin(phase + i) * drift) * 68;
      const y = Math.sin(a * 1.7 + Math.cos(phase + i) * drift) * 74;
      const radius = i % 3 === 0 ? 102 : 70;
      const g = ctx.createRadialGradient(x, y, 0, x, y, radius);
      const light = [82, 29, 62, 88, 39][i % 5];
      const hue = (i % 3 - 1) * c.spread;
      g.addColorStop(0, color(hue, light, .95));
      g.addColorStop(.35, color(hue, light, .7));
      g.addColorStop(1, color(hue, light, 0));
      ctx.fillStyle = g; ctx.fillRect(-110, -110, 220, 220);
    }
  } else if (c.material === "ribbons" || c.material === "prism") {
    ctx.save();
    ctx.rotate(c.seed * .12 + Math.sin(phase) * drift * .25);
    const width = 240 / c.complexity;
    for (let i = -8; i < c.complexity + 8; i++) {
      const p = ribbonPath(c, phase, drift, width, i);
      const offset = ((i % 3 + 3) % 3 - 1) * c.spread;
      const g = ctx.createLinearGradient(-70, -100, 90, 100);
      g.addColorStop(0, color(offset, 77)); g.addColorStop(.5, color(offset + 12, 57)); g.addColorStop(1, color(offset, 39));
      ctx.fillStyle = g; ctx.fill(p);
    }
    ctx.restore();
  }
  if (c.grain > 0) {
    ctx.save();
    // Keep grain density consistent in CSS pixels at every rendered size.
    ctx.scale(200 / size, 200 / size);
    ctx.globalCompositeOperation = "soft-light";
    ctx.globalAlpha *= c.grain / 100;
    ctx.fillStyle = ctx.createPattern(grainTile(), "repeat")!;
    ctx.fillRect(-size, -size, size * 2, size * 2);
    ctx.restore();
  }
  ctx.restore();
}

/** Colors here are editable artwork, independent of the surrounding UI theme. */
function drawAvatar(ctx: CanvasRenderingContext2D, c: AvatarConfig, phase: number, rig: FaceRig, gaze: [number, number], cssSize: number, entranceSeconds = ENTRANCE_SECONDS, workingSeconds = WORKING_SECONDS, shapeMorph?: ShapeMorph, workingCycles = 1) {
  const size = ctx.canvas.width;
  ctx.clearRect(0, 0, size, size);
  ctx.save();
  ctx.scale(size / 200, size / 200);
  const { entrance, entrySide } = applyEntrance(ctx, c, phase, rig, entranceSeconds);
  if (c.family === "fold") {
    const work = workingPose(workingSeconds, workingCycles);
    ctx.translate(0, work.y);
    ctx.rotate(work.tilt * entrySide);
    drawFold(ctx, c, phase, rig, gaze, cssSize, grainTile(), entrance.fold, entrance.faceOpacity, work.turn, shapeMorph);
    ctx.restore(); return;
  }
  drawBackground(ctx, c, phase, size);
  if (c.face) {
    ctx.save(); ctx.clip(silhouette(c, phase));
    drawFace(ctx, c, phase, rig, gaze, cssSize);
    ctx.restore();
    if (c.idle) drawSleepMarks(ctx, c, phase, gaze);
  }
  ctx.restore();
}

type AvatarMotion = {
  phase: number;
  blink: BlinkState;
  shapeMorph: ShapeMorph;
  face: FaceRig;
  expression: FaceRig;
  expressionVelocity: Partial<FaceRig>;
  gaze: [number, number];
  wander: WanderState;
  attention: AttentionState;
  entrance: { key?: number; elapsed: number };
  working: { key?: number; elapsed: number };
};

function createMotion(config: AvatarConfig, appearance: AvatarConfig, target: FaceRig): AvatarMotion {
  // Each visible instance has its own attention. Editing controls keeps its rhythm.
  const wander = createWander(crypto.getRandomValues(new Uint32Array(1))[0] ^ config.seed, config.family === "fold");
  const seed = crypto.getRandomValues(new Uint32Array(1))[0];
  const blink = createBlink(seed);
  const phase = seed / 4294967296 * TAU;
  const attention = createAttention(crypto.getRandomValues(new Uint32Array(1))[0] ^ config.seed);
  return {
    phase, blink, wander, attention,
    shapeMorph: { started: 0, active: false },
    face: target,
    expression: target,
    expressionVelocity: {},
    gaze: gazeAngles(appearance, phase, target, wander.point),
    entrance: { elapsed: ENTRANCE_SECONDS },
    working: { elapsed: WORKING_SECONDS },
  };
}

function syncTimers(
  motion: AvatarMotion, config: AvatarConfig, paused: boolean, workingDuration: number,
  entranceKey?: number, workingKey?: number,
) {
  if (motion.entrance.key !== entranceKey) motion.entrance = { key: entranceKey, elapsed: entranceKey === undefined || paused ? ENTRANCE_SECONDS : 0 };
  if (motion.working.key !== workingKey) {
    motion.working = { key: workingKey, elapsed: workingKey === undefined || paused ? workingDuration : 0 };
    if (workingKey !== undefined) motion.entrance.elapsed = ENTRANCE_SECONDS;
  }
  if (config.idle || workingKey === undefined) motion.working.elapsed = workingDuration;
}

function advanceMotion(
  motion: AvatarMotion, config: AvatarConfig, appearance: AvatarConfig, target: FaceRig,
  workingDuration: number, elapsedMs: number,
) {
  const delta = Math.min(elapsedMs, 64);
  const seconds = delta / 1000;
  motion.entrance.elapsed = Math.min(ENTRANCE_SECONDS, motion.entrance.elapsed + seconds);
  motion.working.elapsed = Math.min(workingDuration, motion.working.elapsed + seconds);
  const base = easeFace(motion.expression ?? target, target, motion.expressionVelocity, seconds);
  motion.expression = base;
  let transitioning = (Object.keys(target) as (keyof FaceRig)[]).some((key) => base[key] !== target[key]) || motion.shapeMorph.active;
  motion.face = config.family === "fold" || base.smile > .2
    ? advanceAttention(motion.attention, seconds * 8 / config.duration, base, appearance)
    : base;
  motion.face.blink = config.idle ? 1 : advanceBlink(motion.blink, seconds);
  transitioning ||= motion.blink.blinking;
  motion.phase = (motion.phase + seconds * TAU / config.duration) % TAU;
  if (!config.idle && config.lookAt === "wander") {
    advanceWander(motion.wander, seconds * 8 / config.duration, config.family === "fold");
  }
  const aim = gazeAngles(appearance, motion.phase, motion.face, motion.wander.point);
  const ease = 1 - Math.exp(-delta / 85);
  motion.gaze = aim.map((v, i) => motion.gaze[i] + (v - motion.gaze[i]) * ease) as [number, number];
  return transitioning;
}

function watchAvatar(
  canvas: HTMLCanvasElement, reduced: MediaQueryList, paused: boolean, config: AvatarConfig,
  drawInitial: () => void, advance: (elapsedMs: number) => boolean,
) {
  let stop: (() => void) | null = null;
  let last = 0;
  let visible = true;
  let transitioning = true;
  const tick = (now: number) => {
    if (!last) last = now;
    if (now - last < (transitioning ? 16 : 32)) return;
    if (visible && !document.hidden) transitioning = advance(now - last);
    last = now;
  };
  // Whether the frame loop should currently run: motion allowed, on screen,
  // and the window visible. The initial `visible = true` is the default the
  // observer confirms asynchronously — start() subscribes off it, and the
  // observer callback that fires at observe() time must not subscribe a
  // second time when it reports the same state.
  const shouldRun = () =>
    !paused && !reduced.matches && config.motion > 0 && visible && !document.hidden;
  const syncSubscription = () => {
    if (shouldRun()) {
      if (!stop) {
        last = 0;
        stop = subscribeFrame(tick);
      }
    } else if (stop) {
      stop();
      stop = null;
    }
  };
  const start = () => {
    stop?.();
    stop = null;
    last = 0;
    drawInitial();
    syncSubscription();
  };
  // A kept timeline can still intersect the viewport while CSS hides it.
  // Until the paused prop changes it needs only its static canvas.
  if (paused) {
    start();
    return;
  }
  let disposed = false;
  const observer = new IntersectionObserver(([entry]) => {
    // The callback fires once at observe() time with the current state.
    // start() already subscribed against the initial `visible = true`, so a
    // same-state callback must not run syncSubscription again (it would
    // re-ensure the subscription; a no-op for the guard here, but the real
    // double-subscribe risk is start() + observer both arming). Only react to
    // an actual intersection flip.
    if (disposed || visible === entry.isIntersecting) return;
    visible = entry.isIntersecting;
    syncSubscription();
  });
  observer.observe(canvas);
  document.addEventListener("visibilitychange", syncSubscription);
  reduced.addEventListener("change", start); start();
  return () => {
    disposed = true;
    stop?.();
    observer.disconnect();
    document.removeEventListener("visibilitychange", syncSubscription);
    reduced.removeEventListener("change", start);
  };
}

export type AvatarProps = { config: AvatarConfig; size?: number; paused?: boolean; label?: string; interactive?: boolean; portrait?: boolean; entranceKey?: number; workingKey?: number; workingCycles?: number };
export function AgentAvatar({ config, size = 64, paused = false, label = "Agent avatar", entranceKey, workingKey, workingCycles = 1 }: AvatarProps) {
  const ref = useRef<HTMLCanvasElement>(null);
  const state = useRef<AvatarMotion | null>(null);
  useEffect(() => {
    const canvas = ref.current;
    if (!canvas) return;
    canvas.width = canvas.height = Math.round(size * Math.min(window.devicePixelRatio || 1, 2));
    // Without a 2D context there is nothing to paint (jsdom, a canvas that
    // refused one): skip the observer and the frame subscription instead of
    // running a loop whose every draw is a no-op.
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    const reduced = window.matchMedia("(prefers-reduced-motion: reduce)");
    const cycles = Math.max(1, Math.floor(workingCycles));
    const workingDuration = WORKING_SECONDS * cycles;
    const appearance = faceAtSize(config, size);
    const target = expressionRig(appearance);
    const motion = state.current ??= createMotion(config, appearance, target);
    syncTimers(motion, config, paused, workingDuration, entranceKey, workingKey);

    const draw = () => drawAvatar(
      ctx, appearance, motion.phase, motion.face, motion.gaze, size, motion.entrance.elapsed,
      motion.working.elapsed, paused || reduced.matches || config.motion === 0 ? undefined : motion.shapeMorph, cycles,
    );
    const drawInitial = () => {
      if (reduced.matches || config.motion === 0) {
        motion.entrance.elapsed = ENTRANCE_SECONDS;
        motion.working.elapsed = workingDuration;
      }
      if (paused || reduced.matches || config.motion === 0) {
        motion.shapeMorph = { started: 0, active: false };
        motion.face = target;
        motion.expression = target;
        motion.expressionVelocity = {};
        // Keep the exact gaze on pause; explicit direction changes still render immediately.
        if (!paused || config.lookAt !== "wander") motion.gaze = gazeAngles(appearance, motion.phase, target, motion.wander.point);
      }
      draw();
    };
    return watchAvatar(canvas, reduced, paused, config, drawInitial, (elapsedMs) => {
      const transitioning = advanceMotion(motion, config, appearance, target, workingDuration, elapsedMs);
      draw();
      return transitioning;
    });
  }, [config, size, paused, entranceKey, workingKey, workingCycles]);
  return <canvas ref={ref} role="img" aria-label={label} style={{ width: size, height: size, maxWidth: "100%", objectFit: "contain" }} />;
}
