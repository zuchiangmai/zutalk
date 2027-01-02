import { useEffect, useRef, useState } from 'react';
import { useSource } from '../bus/source';
import { resolvedThemeSource } from '../bus/channel';
import { barScale } from '../bus/monitor';

/** Lifecycle stage rendered by the dot-matrix dual-trace waveform. */
export type WaveStage = 'connecting' | 'recording' | 'paused' | 'processing' | 'done' | 'failed';

const subframeMs = 20;

const rest = barScale(0);
const grids = {
  compact: { columns: 43, rows: 13 },
  feature: { columns: 61, rows: 27 },
  button: { columns: 27, rows: 15 },
};
type WaveSize = keyof typeof grids;
const frameMs = 1000 / 30;
const frameSec = 1 / 30;
const substepsPerFrame = 4;
const substepSec = 1 / (30 * substepsPerFrame);
const tau = Math.PI * 2;
const leadHistoryLength = 24;
const echoHistoryLength = 28;
const tailFrames = 20;
const adaptiveBaselinePeak = 0.44;
const leadOrigin = 0.14;
const echoOrigin = -0.25;
const reshapeRise = 0.09;
const reshapeRefractoryFrames = 4;
const reshapeEase = 0.3;
const leadReshapeReach = 0.15;
const echoReshapeReach = 0.13;
const reshapeGainFloor = 0.6;
const reshapeGainSpan = 0.85;
const reshapeSeed = 0x2f6e2b1;
const connectUnfoldSec = 0.42;
const connectPulsePeriodSec = 1.25;
const pauseBreathPeriodSec = 5.5;
const processFlowPassSec = 0.55;
const processFlowSpacing = 1.3;
const doneWipeSec = 0.3;
const doneSettleSec = 0.46;
const failedSnapSec = 0.18;
const failedSettleSec = 0.6;

type ControlNode = {
  readonly anchor: number;
  readonly width: number;
  readonly polarity: number;
  readonly baseWeight: number;
  readonly spikeWeight: number;
  readonly slowFreq: number;
  readonly morphFreq: number;
  readonly initSlow: number;
  readonly initMorph: number;
};

const leadNodes: readonly ControlNode[] = [
  { anchor: -0.69, width: 0.12, polarity: 1, baseWeight: 0.5, spikeWeight: 0.52, slowFreq: 0.37, morphFreq: 1.13, initSlow: 0.4, initMorph: 0.8 },
  { anchor: -0.39, width: 0.145, polarity: -1, baseWeight: 0.88, spikeWeight: 0.92, slowFreq: 0.53, morphFreq: 1.61, initSlow: 1.7, initMorph: 2.4 },
  { anchor: -0.12, width: 0.105, polarity: 1, baseWeight: 0.64, spikeWeight: 1.18, slowFreq: 0.71, morphFreq: 2.29, initSlow: 2.9, initMorph: 0.5 },
  { anchor: 0.15, width: 0.125, polarity: -1, baseWeight: 1.12, spikeWeight: 1.08, slowFreq: 0.47, morphFreq: 1.87, initSlow: 0.9, initMorph: 3.7 },
  { anchor: 0.43, width: 0.11, polarity: 1, baseWeight: 0.74, spikeWeight: 0.94, slowFreq: 0.83, morphFreq: 2.63, initSlow: 4.1, initMorph: 1.6 },
  { anchor: 0.69, width: 0.12, polarity: -1, baseWeight: 0.44, spikeWeight: 0.48, slowFreq: 0.61, morphFreq: 1.97, initSlow: 5.2, initMorph: 4.8 },
];

const echoNodes: readonly ControlNode[] = [
  { anchor: -0.62, width: 0.16, polarity: -1, baseWeight: 0.64, spikeWeight: 0.34, slowFreq: 0.31, morphFreq: 0.89, initSlow: 1.2, initMorph: 2.1 },
  { anchor: -0.31, width: 0.17, polarity: 1, baseWeight: 1.02, spikeWeight: 0.54, slowFreq: 0.49, morphFreq: 1.37, initSlow: 2.6, initMorph: 0.7 },
  { anchor: -0.02, width: 0.15, polarity: -1, baseWeight: 0.84, spikeWeight: 0.46, slowFreq: 0.67, morphFreq: 1.79, initSlow: 0.3, initMorph: 4.2 },
  { anchor: 0.26, width: 0.165, polarity: 1, baseWeight: 1.06, spikeWeight: 0.58, slowFreq: 0.43, morphFreq: 1.51, initSlow: 3.8, initMorph: 1.9 },
  { anchor: 0.56, width: 0.155, polarity: -1, baseWeight: 0.7, spikeWeight: 0.38, slowFreq: 0.59, morphFreq: 1.23, initSlow: 5.0, initMorph: 3.3 },
];

function sampleHistory(history: Float32Array, delay: number) {
  const maxIndex = history.length - 1;
  const clamped = Math.max(0, Math.min(maxIndex - 1e-4, delay));
  const index = Math.floor(clamped);
  const frac = clamped - index;
  return history[index] + (history[index + 1] - history[index]) * frac;
}

function leadDelayAt(u: number) {
  return u <= leadOrigin ? (leadOrigin - u) * 9.5 : (u - leadOrigin) * 6.5;
}

function echoDelayAt(u: number) {
  return u >= echoOrigin ? (u - echoOrigin) * 10.5 : (echoOrigin - u) * 7.0;
}

function shapeDrive(input: number) {
  if (input <= 0) return 0;
  return 0.5 * input ** 0.48 + 0.5 * input ** 2.35;
}

function smoothstep(a: number, b: number, x: number) {
  if (b <= a) return x >= b ? 1 : 0;
  const t = Math.max(0, Math.min(1, (x - a) / (b - a)));
  return t * t * (3 - 2 * t);
}

function bump(distance: number, width: number) {
  const scaled = distance / width;
  return Math.exp(-scaled * scaled);
}

function passPosition(progress: number) {
  const p = Math.max(0, Math.min(1, progress));
  return 0.5 - 0.5 * Math.cos(Math.PI * p);
}

/** Normalizes a bar-scaled input level into the 0–1 amplitude drive; single hook for future auto-level gain. */
export function voiceAmplitude(level: number) {
  if (!Number.isFinite(level) || level <= rest) return 0;
  const normalized = (level - rest) / (1 - rest);
  return Math.min(1, normalized ** 0.46);
}

/** Samples the 5×20 ms subframe envelope at `elapsedMs` since the 100 ms block arrived. */
export function subframeLevelAt(subLevels: readonly number[], elapsedMs: number) {
  if (subLevels.length === 0) return 0;
  if (subLevels.length === 1 || elapsedMs <= 0) return subLevels[0];
  const position = elapsedMs / subframeMs;
  const maxIndex = subLevels.length - 1;
  if (position >= maxIndex) return subLevels[maxIndex];
  const index = Math.floor(position);
  const frac = position - index;
  return subLevels[index] + (subLevels[index + 1] - subLevels[index]) * frac;
}

/** Each sample travels across two opposing layered traces shaped by recent envelope history and aperiodic peaks. */
export class VoiceScope {
  private leadHistory = new Float32Array(leadHistoryLength);
  private echoHistory = new Float32Array(echoHistoryLength);
  private accentHistory = new Float32Array(leadHistoryLength);
  private leadHead: Float32Array;
  private leadTail: Float32Array;
  private echoHead: Float32Array;
  private echoTail: Float32Array;
  private leadY: Float32Array;
  private echoY: Float32Array;
  private leadAmpColumn: Float32Array;
  private echoAmpColumn: Float32Array;
  private taperColumn: Float32Array;
  private leadNodePos = new Float32Array(leadNodes.length);
  private leadNodeInvW = new Float32Array(leadNodes.length);
  private leadNodeAmp = new Float32Array(leadNodes.length);
  private echoNodePos = new Float32Array(echoNodes.length);
  private echoNodeInvW = new Float32Array(echoNodes.length);
  private echoNodeAmp = new Float32Array(echoNodes.length);
  private leadSlowPhases = Float32Array.from(leadNodes, n => n.initSlow);
  private leadMorphPhases = Float32Array.from(leadNodes, n => n.initMorph);
  private echoSlowPhases = Float32Array.from(echoNodes, n => n.initSlow);
  private echoMorphPhases = Float32Array.from(echoNodes, n => n.initMorph);
  private leadShift = new Float32Array(leadNodes.length);
  private leadShiftTarget = new Float32Array(leadNodes.length);
  private leadGain = new Float32Array(leadNodes.length).fill(1);
  private leadGainTarget = new Float32Array(leadNodes.length).fill(1);
  private echoShift = new Float32Array(echoNodes.length);
  private echoShiftTarget = new Float32Array(echoNodes.length);
  private echoGain = new Float32Array(echoNodes.length).fill(1);
  private echoGainTarget = new Float32Array(echoNodes.length).fill(1);
  private seed = reshapeSeed;
  private sinceReshape = reshapeRefractoryFrames;
  private leadRipplePhase = 0.6;
  private echoRipplePhase = 2.1;
  private light: Float32Array;
  readonly fresh: Float32Array;
  readonly leadShare: Float32Array;
  readonly columns: number;
  readonly rows: number;
  private leadEnvelope = 0;
  private leadSpring = 0;
  private leadVelocity = 0;
  private echoEnvelope = 0;
  private echoSpring = 0;
  private echoVelocity = 0;
  private previousDrive = 0;
  private deltaFlux = 0;
  private accent = 0;
  private recentPeak = adaptiveBaselinePeak;
  private tail = 0;
  private currentStage: WaveStage = 'recording';
  private stageElapsed = 0;
  private stageSettled = true;

  constructor(size: WaveSize = 'compact') {
    this.columns = grids[size].columns;
    this.rows = grids[size].rows;
    const count = this.columns * this.rows;
    this.leadHead = new Float32Array(count);
    this.leadTail = new Float32Array(count);
    this.echoHead = new Float32Array(count);
    this.echoTail = new Float32Array(count);
    this.leadY = new Float32Array(this.columns);
    this.echoY = new Float32Array(this.columns);
    this.leadAmpColumn = new Float32Array(this.columns);
    this.echoAmpColumn = new Float32Array(this.columns);
    this.taperColumn = new Float32Array(this.columns);
    this.light = new Float32Array(count);
    this.fresh = new Float32Array(count);
    this.leadShare = new Float32Array(count);
  }

  get stage(): WaveStage {
    return this.currentStage;
  }

  get settled() {
    if (this.currentStage === 'recording') return this.tail === 0;
    return this.stageSettled;
  }

  private roll() {
    this.seed = (Math.imul(this.seed, 1664525) + 1013904223) >>> 0;
    return this.seed / 0x100000000;
  }

  private reshape() {
    for (let i = 0; i < leadNodes.length; i++) {
      this.leadShiftTarget[i] = (this.roll() * 2 - 1) * leadReshapeReach;
      this.leadGainTarget[i] = reshapeGainFloor + reshapeGainSpan * this.roll();
    }
    for (let i = 0; i < echoNodes.length; i++) {
      this.echoShiftTarget[i] = (this.roll() * 2 - 1) * echoReshapeReach;
      this.echoGainTarget[i] = reshapeGainFloor + reshapeGainSpan * this.roll();
    }
    this.sinceReshape = 0;
  }

  private clearState() {
    this.leadShift.fill(0);
    this.leadShiftTarget.fill(0);
    this.leadGain.fill(1);
    this.leadGainTarget.fill(1);
    this.echoShift.fill(0);
    this.echoShiftTarget.fill(0);
    this.echoGain.fill(1);
    this.echoGainTarget.fill(1);
    this.sinceReshape = reshapeRefractoryFrames;
    this.leadHistory.fill(0);
    this.echoHistory.fill(0);
    this.accentHistory.fill(0);
    this.leadHead.fill(0);
    this.leadTail.fill(0);
    this.echoHead.fill(0);
    this.echoTail.fill(0);
    for (let i = 0; i < leadNodes.length; i++) {
      this.leadSlowPhases[i] = leadNodes[i].initSlow;
      this.leadMorphPhases[i] = leadNodes[i].initMorph;
    }
    for (let i = 0; i < echoNodes.length; i++) {
      this.echoSlowPhases[i] = echoNodes[i].initSlow;
      this.echoMorphPhases[i] = echoNodes[i].initMorph;
    }
    this.leadRipplePhase = 0.6;
    this.echoRipplePhase = 2.1;
    this.leadEnvelope = 0;
    this.leadSpring = 0;
    this.leadVelocity = 0;
    this.echoEnvelope = 0;
    this.echoSpring = 0;
    this.echoVelocity = 0;
    this.previousDrive = 0;
    this.deltaFlux = 0;
    this.accent = 0;
    this.recentPeak = adaptiveBaselinePeak;
  }

  private clearPhosphor() {
    this.leadHead.fill(0);
    this.leadTail.fill(0);
    this.echoHead.fill(0);
    this.echoTail.fill(0);
    this.light.fill(0);
    this.fresh.fill(0);
    this.leadShare.fill(0);
  }

  private rasterizeStage(
    leadBrightCol: Float32Array,
    echoBrightCol: Float32Array,
    leadHeadDecay: number,
    leadTailDecay: number,
    echoHeadDecay: number,
    echoTailDecay: number,
    tailMix: number,
    immediate: boolean,
  ) {
    const { columns, rows } = this;
    const mid = (rows - 1) / 2;
    if (immediate) {
      this.leadHead.fill(0);
      this.leadTail.fill(0);
      this.echoHead.fill(0);
      this.echoTail.fill(0);
    }
    for (let x = 0; x < columns; x++) {
      const left = Math.max(0, x - 1);
      const right = Math.min(columns - 1, x + 1);
      const span = Math.max(1, right - left);
      const leadSlope = (this.leadY[right] - this.leadY[left]) / span;
      const echoSlope = (this.echoY[right] - this.echoY[left]) / span;
      const leadNorm = Math.hypot(1, leadSlope);
      const echoNorm = Math.hypot(1, echoSlope);
      const taper = this.taperColumn[x];
      const la = this.leadAmpColumn[x];
      const ea = this.echoAmpColumn[x];
      const leadWidth = 0.5 + mid * 0.012 + (0.34 + mid * 0.04) * Math.sqrt(la * taper);
      const echoWidth = 0.46 + mid * 0.011 + (0.3 + mid * 0.034) * Math.sqrt(ea * taper);
      const leadBright = leadBrightCol[x];
      const echoBright = echoBrightCol[x];
      for (let y = 0; y < rows; y++) {
        const dy = y - mid;
        const dot = y * columns + x;
        const leadDist = Math.abs(dy - this.leadY[x]) / leadNorm;
        const echoDist = Math.abs(dy - this.echoY[x]) / echoNorm;
        const leadFocus = (leadDist / leadWidth) ** 2;
        const echoFocus = (echoDist / echoWidth) ** 2;
        const leadBeam = Math.exp(-leadFocus);
        const echoBeam = Math.exp(-echoFocus);
        const leadCore = leadBright * leadBeam;
        const echoCore = echoBright * echoBeam;
        const leadInstant = leadBright * (0.88 * leadBeam + 0.12 * Math.exp(-0.28 * leadFocus));
        const echoInstant = echoBright * (0.88 * echoBeam + 0.12 * Math.exp(-0.32 * echoFocus));
        this.leadHead[dot] = Math.max(this.leadHead[dot] * leadHeadDecay, leadCore);
        this.leadTail[dot] = Math.max(this.leadTail[dot] * leadTailDecay, leadCore);
        this.echoHead[dot] = Math.max(this.echoHead[dot] * echoHeadDecay, echoCore);
        this.echoTail[dot] = Math.max(this.echoTail[dot] * echoTailDecay, echoCore);
        const lead = Math.min(1, Math.max(leadInstant, this.leadHead[dot], 0.34 * tailMix * this.leadTail[dot]));
        const echo = Math.min(1, Math.max(echoInstant, this.echoHead[dot], 0.62 * tailMix * this.echoTail[dot]));
        const power = 1 - (1 - lead) * (1 - echo);
        const total = lead + echo;
        this.light[dot] = power;
        this.fresh[dot] = Math.min(1, (leadInstant + echoInstant) / Math.max(1e-4, total));
        this.leadShare[dot] = lead / Math.max(1e-4, total);
      }
    }
    return this.light;
  }

  private stepNonRecording(stage: Exclude<WaveStage, 'recording'>, immediate: boolean) {
    const { columns, rows } = this;
    const center = (columns - 1) / 2;
    const mid = (rows - 1) / 2;
    const half = mid - 0.05;
    if (immediate) {
      this.stageElapsed = stage === 'done' ? doneSettleSec : stage === 'failed' ? failedSettleSec : connectUnfoldSec;
    } else {
      this.stageElapsed += frameSec;
    }
    const elapsed = this.stageElapsed;
    const leadBright = new Float32Array(columns);
    const echoBright = new Float32Array(columns);

    if (stage === 'connecting') {
      const reach = immediate ? 1.25 : 1.15 * passPosition(elapsed / connectUnfoldSec);
      const headBoost = immediate ? 0 : 0.72 * (1 - smoothstep(0.08, connectUnfoldSec, elapsed));
      const unfold = immediate ? 1 : smoothstep(0, 0.08, elapsed);
      const pulseAge = Math.max(0, elapsed - connectUnfoldSec) % connectPulsePeriodSec;
      const pulseFront = (pulseAge / connectPulsePeriodSec) * 1.18;
      const pulseFade = immediate || elapsed <= connectUnfoldSec
        ? 0
        : smoothstep(0, 0.14, pulseAge) * (1 - smoothstep(0.55, 1.1, pulseFront));
      const phase = immediate ? 0.5 : elapsed * 1.6;
      for (let x = 0; x < columns; x++) {
        const u = (x - center) / center;
        const d = Math.abs(u);
        const taper = (1 - u * u) ** 1.1;
        this.taperColumn[x] = taper;
        const drawn = unfold * (1 - smoothstep(Math.max(0, reach - 0.24), Math.max(0.001, reach), d));
        const scanHead = headBoost * bump(d - reach, 0.14);
        const pulse = 0.42 * pulseFade * bump(d - pulseFront, 0.18);
        const env = 0.14 * drawn;
        this.leadAmpColumn[x] = env + 0.25 * (scanHead + pulse);
        this.echoAmpColumn[x] = env * 0.85 + 0.2 * pulse;
        this.leadY[x] = half * 0.24 * drawn * taper * (0.68 * Math.sin(3.6 * u - phase) + 0.32 * Math.cos(6.4 * u + 0.7 * phase));
        this.echoY[x] = half * 0.18 * drawn * taper * (0.65 * Math.cos(3.1 * u + 0.8 * phase) - 0.35 * Math.sin(5.5 * u - 0.6 * phase));
        const endFade = 0.18 + 0.82 * Math.sqrt(taper);
        leadBright[x] = Math.min(1, (0.44 * drawn + scanHead + pulse) * endFade);
        echoBright[x] = Math.min(0.66, (0.3 * drawn + 0.55 * (scanHead + pulse)) * endFade);
      }
      this.stageSettled = immediate;
      return this.rasterizeStage(leadBright, echoBright, 0.48, 0.62, 0.72, 0.82, 1, immediate);
    }

    if (stage === 'paused') {
      const breath = immediate ? 0.5 : 0.5 + 0.5 * Math.sin((elapsed * tau) / pauseBreathPeriodSec);
      const swell = 0.08 + 0.05 * breath;
      const brightScale = 0.36 + 0.14 * breath;
      for (let x = 0; x < columns; x++) {
        const u = (x - center) / center;
        const taper = (1 - u * u) ** 1.1;
        this.taperColumn[x] = taper;
        this.leadAmpColumn[x] = swell * 0.5;
        this.echoAmpColumn[x] = swell * 0.4;
        this.leadY[x] = half * swell * taper * Math.sin(3.1 * u + 0.35);
        this.echoY[x] = half * swell * 0.75 * taper * Math.cos(2.7 * u - 0.5);
        const endFade = 0.2 + 0.8 * Math.sqrt(taper);
        leadBright[x] = brightScale * endFade;
        echoBright[x] = brightScale * 0.62 * endFade;
      }
      this.stageSettled = immediate;
      return this.rasterizeStage(leadBright, echoBright, 0.44, 0.58, 0.68, 0.78, 1, immediate);
    }

    if (stage === 'processing') {
      const period = 2 * processFlowPassSec;
      const speed = processFlowSpacing / period;
      const offset = immediate ? 0 : ((elapsed * speed) % processFlowSpacing) - processFlowSpacing / 2;
      const phase = immediate ? 0.4 : elapsed * 2.1;
      const enter = immediate ? 1 : smoothstep(0, 0.24, elapsed);
      for (let x = 0; x < columns; x++) {
        const u = (x - center) / center;
        const taper = (1 - u * u) ** 1.1;
        this.taperColumn[x] = taper;
        const wrapped = ((((u - offset + processFlowSpacing / 2) % processFlowSpacing) + processFlowSpacing) % processFlowSpacing) - processFlowSpacing / 2;
        const flow = immediate ? 0.35 : bump(wrapped, 0.22) * enter;
        const leadEnv = 0.28 + 0.26 * flow;
        const echoEnv = 0.22 + 0.18 * flow;
        this.leadAmpColumn[x] = leadEnv;
        this.echoAmpColumn[x] = echoEnv;
        this.leadY[x] = half * (0.34 + 0.22 * flow) * taper * (0.72 * Math.sin(4.4 * u - phase) + 0.28 * Math.cos(7.8 * u + 0.5 * phase));
        this.echoY[x] = half * (0.28 + 0.16 * flow) * taper * (0.68 * Math.cos(3.8 * u - 0.8 * phase) - 0.32 * Math.sin(6.5 * u + 0.4 * phase));
        const endFade = 0.16 + 0.84 * Math.sqrt(taper);
        leadBright[x] = Math.min(1, (0.48 + 0.52 * flow) * endFade);
        echoBright[x] = Math.min(0.68, (0.32 + 0.34 * flow) * endFade);
      }
      this.stageSettled = immediate;
      return this.rasterizeStage(leadBright, echoBright, 0.48, 0.62, 0.74, 0.84, 1, immediate);
    }

    if (stage === 'done') {
      if (immediate || elapsed >= doneSettleSec) {
        this.clearPhosphor();
        this.stageSettled = true;
        return this.light;
      }
      const front = 1.2 * passPosition(elapsed / doneWipeSec);
      const flash = smoothstep(0, 0.04, elapsed) * (1 - smoothstep(0.22, 0.34, elapsed));
      const tailMix = 1 - smoothstep(0, 0.2, elapsed);
      for (let x = 0; x < columns; x++) {
        const u = (x - center) / center;
        const d = Math.abs(u);
        const taper = (1 - u * u) ** 1.1;
        this.taperColumn[x] = taper;
        const keep = smoothstep(front - 0.22, front - 0.04, d);
        const ring = 0.92 * flash * bump(d - front, 0.14);
        this.leadAmpColumn[x] = 0.18 * keep + 0.35 * ring;
        this.echoAmpColumn[x] = 0.14 * keep + 0.22 * ring;
        this.leadY[x] = half * 0.22 * keep * taper * Math.sin(4.2 * u);
        this.echoY[x] = half * 0.16 * keep * taper * Math.cos(3.5 * u);
        const endFade = 0.16 + 0.84 * Math.sqrt(taper);
        leadBright[x] = Math.min(1, (0.48 * keep + ring) * endFade);
        echoBright[x] = Math.min(0.64, (0.3 * keep + 0.55 * ring) * endFade);
      }
      this.stageSettled = false;
      return this.rasterizeStage(leadBright, echoBright, 0.32, 0.4, 0.46, 0.54, tailMix, false);
    }

    const tremor = immediate ? 0 : 1 - smoothstep(0, failedSnapSec, elapsed);
    const snap = 0.07 + 0.18 * tremor;
    const highlight = 0.66 + 0.26 * tremor;
    for (let x = 0; x < columns; x++) {
      const u = (x - center) / center;
      const taper = (1 - u * u) ** 1.1;
      this.taperColumn[x] = taper;
      this.leadAmpColumn[x] = 0.16 + 0.2 * tremor;
      this.echoAmpColumn[x] = 0.12 + 0.14 * tremor;
      this.leadY[x] = half * snap * taper * Math.sin(5.2 * u + 0.6);
      this.echoY[x] = -half * snap * 0.72 * taper * Math.sin(4.1 * u - 0.4);
      const endFade = 0.22 + 0.78 * Math.sqrt(taper);
      leadBright[x] = Math.min(1, highlight * endFade);
      echoBright[x] = Math.min(0.62, highlight * 0.56 * endFade);
    }
    this.stageSettled = immediate || elapsed >= failedSettleSec;
    return this.rasterizeStage(leadBright, echoBright, 0.4, 0.52, 0.56, 0.66, 1, immediate);
  }

  step(volume: number, immediate = false, stage: WaveStage = this.currentStage) {
    if (stage !== this.currentStage) {
      this.currentStage = stage;
      this.stageElapsed = 0;
      this.stageSettled = immediate;
      if (stage === 'recording' && immediate) this.clearState();
    }
    if (this.currentStage !== 'recording') {
      return this.stepNonRecording(this.currentStage, immediate);
    }

    const input = Number.isFinite(volume) ? Math.max(0, Math.min(1, volume)) : 0;
    const { columns, rows } = this;
    const center = (columns - 1) / 2;
    const mid = (rows - 1) / 2;
    if (immediate) {
      this.clearState();
      const base = shapeDrive(input);
      this.leadHistory.fill(base);
      this.echoHistory.fill(base * 0.9);
      this.accentHistory.fill(base * base * 0.58);
      this.leadEnvelope = base;
      this.leadSpring = base;
      this.echoEnvelope = base * 0.9;
      this.echoSpring = base * 0.9;
      this.previousDrive = base;
    } else {
      this.leadHistory.copyWithin(1, 0, leadHistoryLength - 1);
      this.echoHistory.copyWithin(1, 0, echoHistoryLength - 1);
      this.accentHistory.copyWithin(1, 0, leadHistoryLength - 1);
      const quietLift = 1 + 0.48 * Math.max(0, 1 - this.recentPeak / 0.82);
      const shaped = shapeDrive(input);
      const drive = input > 0 ? Math.min(1.08, shaped * (1 + (quietLift - 1) * (1 - shaped * 0.72))) : 0;
      const change = Math.abs(drive - this.previousDrive);
      const rise = Math.max(0, drive - this.previousDrive);
      this.previousDrive = drive;
      this.sinceReshape++;
      if (rise > reshapeRise && this.sinceReshape >= reshapeRefractoryFrames) this.reshape();
      for (let i = 0; i < leadNodes.length; i++) {
        this.leadShift[i] += (this.leadShiftTarget[i] - this.leadShift[i]) * reshapeEase;
        this.leadGain[i] += (this.leadGainTarget[i] - this.leadGain[i]) * reshapeEase;
      }
      for (let i = 0; i < echoNodes.length; i++) {
        this.echoShift[i] += (this.echoShiftTarget[i] - this.echoShift[i]) * reshapeEase;
        this.echoGain[i] += (this.echoGainTarget[i] - this.echoGain[i]) * reshapeEase;
      }
      this.deltaFlux = Math.min(1, this.deltaFlux * 0.78 + change * 2.4);
      this.accent = Math.min(0.68, this.accent * 0.54 + rise * 1.18 + Math.max(0, drive - 0.58) * 0.26);

      const leadOmega = tau * 7.2;
      const echoOmega = tau * 5.2;
      for (let s = 0; s < substepsPerFrame; s++) {
        const h = substepSec;
        if (input > this.recentPeak) {
          this.recentPeak += (input - this.recentPeak) * (1 - Math.exp(-h / 0.055));
        } else {
          this.recentPeak += (adaptiveBaselinePeak - this.recentPeak) * (1 - Math.exp(-h / 2.4));
        }
        const leadTau = drive > this.leadEnvelope ? 0.012 : 0.048;
        this.leadEnvelope += (drive - this.leadEnvelope) * (1 - Math.exp(-h / leadTau));
        this.leadVelocity += (-leadOmega * leadOmega * (this.leadSpring - this.leadEnvelope) - 2 * 0.62 * leadOmega * this.leadVelocity) * h;
        this.leadSpring = Math.max(0, Math.min(1.12, this.leadSpring + this.leadVelocity * h));

        const echoTarget = drive * 0.9;
        const echoTau = echoTarget > this.echoEnvelope ? 0.026 : 0.092;
        this.echoEnvelope += (echoTarget - this.echoEnvelope) * (1 - Math.exp(-h / echoTau));
        this.echoVelocity += (-echoOmega * echoOmega * (this.echoSpring - this.echoEnvelope) - 2 * 0.66 * echoOmega * this.echoVelocity) * h;
        this.echoSpring = Math.max(0, Math.min(1.04, this.echoSpring + this.echoVelocity * h));

        const leadSlowRate = h * (0.18 + 0.36 * this.leadEnvelope + 0.65 * this.deltaFlux);
        const leadMorphRate = h * (0.07 * this.leadEnvelope + 1.55 * this.deltaFlux);
        for (let i = 0; i < leadNodes.length; i++) {
          this.leadSlowPhases[i] = (this.leadSlowPhases[i] + leadSlowRate * leadNodes[i].slowFreq) % tau;
          this.leadMorphPhases[i] = (this.leadMorphPhases[i] + leadMorphRate * leadNodes[i].morphFreq) % tau;
        }
        const echoSlowRate = h * (0.15 + 0.3 * this.echoEnvelope + 0.52 * this.deltaFlux);
        const echoMorphRate = h * (0.05 * this.echoEnvelope + 1.2 * this.deltaFlux);
        for (let i = 0; i < echoNodes.length; i++) {
          this.echoSlowPhases[i] = (this.echoSlowPhases[i] + echoSlowRate * echoNodes[i].slowFreq) % tau;
          this.echoMorphPhases[i] = (this.echoMorphPhases[i] + echoMorphRate * echoNodes[i].morphFreq) % tau;
        }
        this.leadRipplePhase = (this.leadRipplePhase + h * (0.28 * this.leadEnvelope + 1.85 * this.deltaFlux)) % tau;
        this.echoRipplePhase = (this.echoRipplePhase + h * (0.22 * this.echoEnvelope + 1.35 * this.deltaFlux)) % tau;
      }
      this.leadHistory[0] = Math.min(1.08, Math.max(this.leadSpring, drive * 0.85));
      this.echoHistory[0] = Math.min(1.0, Math.max(this.echoSpring, drive * 0.62));
      this.accentHistory[0] = input > 0 ? this.accent : this.accent * 0.35;
    }
    this.tail = input > 0 ? tailFrames : immediate ? 0 : Math.max(0, this.tail - 1);
    if (this.settled && input === 0) {
      this.clearState();
    }

    for (let i = 0; i < leadNodes.length; i++) {
      const node = leadNodes[i];
      const sp = this.leadSlowPhases[i];
      const mp = this.leadMorphPhases[i];
      const pos = node.anchor + this.leadShift[i] + 0.044 * Math.sin(sp) + 0.024 * Math.cos(mp);
      const delay = leadDelayAt(pos);
      const localEnv = sampleHistory(this.leadHistory, delay);
      const localAccent = sampleHistory(this.accentHistory, delay);
      const wid = node.width * (1 - 0.16 * localAccent + 0.07 * Math.cos(sp * 0.7));
      const sculpt = 0.68 + 0.2 * Math.sin(sp + 0.7) + 0.12 * Math.cos(mp);
      const spike = localAccent * node.spikeWeight * (0.62 + 0.38 * Math.sin(mp + 1.1));
      this.leadNodePos[i] = pos;
      this.leadNodeInvW[i] = 1 / wid;
      this.leadNodeAmp[i] = node.polarity * this.leadGain[i] * (localEnv * node.baseWeight * sculpt + spike);
    }

    for (let i = 0; i < echoNodes.length; i++) {
      const node = echoNodes[i];
      const sp = this.echoSlowPhases[i];
      const mp = this.echoMorphPhases[i];
      const pos = node.anchor + this.echoShift[i] + 0.048 * Math.cos(sp) + 0.022 * Math.sin(mp);
      const delay = echoDelayAt(pos);
      const localEnv = sampleHistory(this.echoHistory, delay);
      const localAccent = sampleHistory(this.accentHistory, delay);
      const wid = node.width * (1 - 0.1 * localAccent + 0.08 * Math.sin(sp * 0.8));
      const sculpt = 0.66 + 0.22 * Math.cos(sp + 0.5) + 0.12 * Math.sin(mp);
      const spike = localAccent * node.spikeWeight * (0.55 + 0.45 * Math.cos(mp + 0.8));
      this.echoNodePos[i] = pos;
      this.echoNodeInvW[i] = 1 / wid;
      this.echoNodeAmp[i] = node.polarity * this.echoGain[i] * (localEnv * node.baseWeight * sculpt + spike);
    }

    const half = mid - 0.05;
    const leadRippleA = Math.cos(this.leadRipplePhase);
    const leadRippleB = Math.sin(this.leadRipplePhase * 0.67);
    const echoRippleA = Math.sin(this.echoRipplePhase);
    const echoRippleB = Math.cos(this.echoRipplePhase * 0.73);
    for (let x = 0; x < columns; x++) {
      const u = (x - center) / center;
      const taper = (1 - u * u) ** 1.1;
      this.taperColumn[x] = taper;

      const la = sampleHistory(this.leadHistory, leadDelayAt(u));
      const ea = sampleHistory(this.echoHistory, echoDelayAt(u));
      this.leadAmpColumn[x] = la;
      this.echoAmpColumn[x] = ea;

      let leadSum = 0;
      for (let i = 0; i < leadNodes.length; i++) {
        const d = (u - this.leadNodePos[i]) * this.leadNodeInvW[i];
        leadSum += this.leadNodeAmp[i] * Math.exp(-d * d);
      }
      leadSum += 0.08 * la * (Math.sin(7.3 * u + 0.4) * leadRippleA + 0.55 * Math.cos(11.9 * u - 0.8) * leadRippleB);

      let echoSum = 0;
      for (let i = 0; i < echoNodes.length; i++) {
        const d = (u - this.echoNodePos[i]) * this.echoNodeInvW[i];
        echoSum += this.echoNodeAmp[i] * Math.exp(-d * d);
      }
      echoSum += 0.07 * ea * (Math.cos(6.1 * u - 0.5) * echoRippleA + 0.5 * Math.sin(10.3 * u + 0.7) * echoRippleB);

      this.leadY[x] = half * Math.tanh(1.42 * leadSum) * taper;
      this.echoY[x] = half * Math.tanh(1.26 * echoSum) * taper;
    }

    for (let x = 0; x < columns; x++) {
      const left = Math.max(0, x - 1);
      const right = Math.min(columns - 1, x + 1);
      const span = Math.max(1, right - left);
      const leadSlope = (this.leadY[right] - this.leadY[left]) / span;
      const echoSlope = (this.echoY[right] - this.echoY[left]) / span;
      const leadNorm = Math.hypot(1, leadSlope);
      const echoNorm = Math.hypot(1, echoSlope);
      const la = this.leadAmpColumn[x];
      const ea = this.echoAmpColumn[x];
      const taper = this.taperColumn[x];
      const leadWidth = 0.5 + mid * 0.012 + (0.34 + mid * 0.04) * Math.sqrt(la * taper);
      const echoWidth = 0.46 + mid * 0.011 + (0.3 + mid * 0.034) * Math.sqrt(ea * taper);
      const endFade = 0.14 + 0.86 * Math.sqrt(taper);
      const leadSlopeAttenuation = 0.64 + 0.36 / Math.sqrt(1 + 0.2 * leadSlope * leadSlope);
      const echoSlopeAttenuation = 0.6 + 0.4 / Math.sqrt(1 + 0.2 * echoSlope * echoSlope);
      const leadBright = Math.min(1, (0.4 + 0.64 * Math.sqrt(la)) * endFade * leadSlopeAttenuation);
      const echoBright = Math.min(0.68, (0.3 + 0.52 * Math.sqrt(ea)) * endFade * echoSlopeAttenuation);
      for (let y = 0; y < rows; y++) {
        const dy = y - mid;
        const dot = y * columns + x;
        const leadDist = Math.abs(dy - this.leadY[x]) / leadNorm;
        const echoDist = Math.abs(dy - this.echoY[x]) / echoNorm;
        const leadFocus = (leadDist / leadWidth) ** 2;
        const echoFocus = (echoDist / echoWidth) ** 2;
        const leadBeam = Math.exp(-leadFocus);
        const echoBeam = Math.exp(-echoFocus);
        const leadCore = leadBright * leadBeam;
        const echoCore = echoBright * echoBeam;
        const leadInstant = leadBright * (0.88 * leadBeam + 0.12 * Math.exp(-0.28 * leadFocus));
        const echoInstant = echoBright * (0.88 * echoBeam + 0.12 * Math.exp(-0.32 * echoFocus));
        this.leadHead[dot] = Math.max(this.leadHead[dot] * 0.44, leadCore);
        this.leadTail[dot] = Math.max(this.leadTail[dot] * 0.58, leadCore);
        this.echoHead[dot] = Math.max(this.echoHead[dot] * 0.72, echoCore);
        this.echoTail[dot] = Math.max(this.echoTail[dot] * 0.82, echoCore);
        const lead = Math.min(1, Math.max(leadInstant, this.leadHead[dot], 0.34 * this.leadTail[dot]));
        const echo = Math.min(1, Math.max(echoInstant, this.echoHead[dot], 0.62 * this.echoTail[dot]));
        const power = 1 - (1 - lead) * (1 - echo);
        const total = lead + echo;
        this.light[dot] = power;
        this.fresh[dot] = Math.min(1, (leadInstant + echoInstant) / Math.max(1e-4, total));
        this.leadShare[dot] = lead / Math.max(1e-4, total);
      }
    }
    return this.light;
  }
}

function draw(
  ctx: CanvasRenderingContext2D,
  scope: VoiceScope,
  light: Float32Array,
  softFill: string | CanvasGradient,
  crestFill: string | CanvasGradient,
) {
  const { columns, rows, fresh, leadShare } = scope;
  ctx.clearRect(0, 0, columns, rows);
  ctx.fillStyle = softFill;
  for (let i = 0; i < light.length; i++) {
    const glow = light[i];
    if (glow < 0.018) continue;
    const f = fresh[i];
    if (leadShare[i] * (0.45 + 0.55 * f) >= 0.56) continue;
    ctx.globalAlpha = glow ** (1.38 - 0.34 * f) * (0.76 + 0.16 * f);
    ctx.beginPath();
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, (0.17 + 0.14 * glow ** 0.65) * (0.8 + 0.2 * f), 0, tau);
    ctx.fill();
  }
  ctx.fillStyle = crestFill;
  for (let i = 0; i < light.length; i++) {
    const glow = light[i];
    if (glow < 0.018) continue;
    const f = fresh[i];
    if (leadShare[i] * (0.45 + 0.55 * f) < 0.56) continue;
    ctx.globalAlpha = glow ** (1.06 - 0.18 * f);
    ctx.beginPath();
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, (0.21 + 0.18 * glow ** 0.62) * (0.88 + 0.12 * f), 0, tau);
    ctx.fill();
  }
}

type SubframePlayback = {
  readonly values: readonly number[];
  readonly startedAt: number;
};

type WavePalette = {
  baseColor: string;
  crestFill: string | CanvasGradient;
};

function readPalette(canvas: HTMLCanvasElement, ctx: CanvasRenderingContext2D, columns: number): WavePalette {
  const style = getComputedStyle(canvas);
  const baseColor = style.color;
  const crestColor = style.getPropertyValue('--wave-crest').trim() || baseColor;
  const crestFill = ctx.createLinearGradient(0, 0, columns, 0);
  crestFill.addColorStop(0, baseColor);
  crestFill.addColorStop(0.5, crestColor);
  crestFill.addColorStop(1, baseColor);
  return { baseColor, crestFill };
}

/** Capture timestamp for recording, or the delivered signal object for untimed input tests. */
export function useFreshLevel(sample: object | number, active: boolean) {
  const [expired, setExpired] = useState<object | number | null>(null);
  useEffect(() => {
    if (!active) return;
    const timer = setTimeout(() => setExpired(sample), 450);
    return () => clearTimeout(timer);
  }, [sample, active]);
  return active && expired !== sample;
}

/** Canvas isolates meter drawing from React renders, the recording clock and the capture thread. */
export function VoiceWave({
  level = 0,
  subLevels,
  stage = 'recording',
  size = 'compact',
  active = true,
  artwork = false,
  className = '',
}: {
  level?: number;
  subLevels?: readonly number[];
  stage?: WaveStage;
  size?: WaveSize;
  active?: boolean;
  artwork?: boolean;
  className?: string;
}) {
  const ref = useRef<HTMLCanvasElement>(null);
  const theme = useSource(resolvedThemeSource);
  const { columns, rows } = grids[size];
  const value = active ? voiceAmplitude(level) : 0;
  const target = useRef(value);
  const stageRef = useRef<WaveStage>(stage);
  const playbackRef = useRef<SubframePlayback | null>(null);
  const paletteRef = useRef<WavePalette | null>(null);
  const wake = useRef<() => void>(undefined);

  useEffect(() => {
    target.current = value;
    stageRef.current = stage;
    if (active && stage === 'recording' && subLevels && subLevels.length > 0) {
      playbackRef.current = {
        values: subLevels.map(voiceAmplitude),
        startedAt: performance.now(),
      };
    } else {
      playbackRef.current = null;
    }
    const canvas = ref.current;
    if (canvas && typeof CanvasRenderingContext2D !== 'undefined') {
      const ctx = canvas.getContext('2d');
      if (ctx) paletteRef.current = readPalette(canvas, ctx, columns);
    }
    wake.current?.();
  }, [value, subLevels, stage, active, theme, columns]);

  useEffect(() => {
    const canvas = ref.current;
    if (!canvas || typeof CanvasRenderingContext2D === 'undefined') return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const scope = new VoiceScope(size);
    paletteRef.current = readPalette(canvas, ctx, columns);
    ctx.setTransform(canvas.width / columns, 0, 0, canvas.height / rows, 0, 0);
    if (artwork) {
      const renderArtwork = () => {
        const palette = paletteRef.current ?? readPalette(canvas, ctx, columns);
        draw(ctx, scope, scope.step(0.93, true, 'recording'), palette.baseColor, palette.crestFill);
      };
      wake.current = renderArtwork;
      renderArtwork();
      return () => {
        wake.current = undefined;
      };
    }
    const motion = window.matchMedia('(prefers-reduced-motion: reduce)');
    let frame: number | undefined;
    let last = 0;
    const sampleDrive = (now: number): { drive: number; playing: boolean } => {
      if (stageRef.current !== 'recording') return { drive: 0, playing: false };
      const playback = playbackRef.current;
      if (!playback) return { drive: target.current, playing: false };
      const elapsed = Math.max(0, now - playback.startedAt);
      const playing = elapsed < playback.values.length * subframeMs;
      return { drive: subframeLevelAt(playback.values, elapsed), playing };
    };
    const wantsAnimation = (playing: boolean) => {
      if (motion.matches || document.hidden) return false;
      const cur = stageRef.current;
      if (cur !== scope.stage) return true;
      if (cur === 'connecting' || cur === 'paused' || cur === 'processing') return true;
      if (cur === 'done' || cur === 'failed') return !scope.settled;
      return !scope.settled || target.current > 0 || playing;
    };
    const tick = (now: number) => {
      frame = undefined;
      let playing = false;
      if (now - last >= frameMs - 1) {
        last = now;
        const sampled = sampleDrive(now);
        playing = sampled.playing;
        const palette = paletteRef.current ?? readPalette(canvas, ctx, columns);
        draw(ctx, scope, scope.step(sampled.drive, false, stageRef.current), palette.baseColor, palette.crestFill);
      } else {
        playing = sampleDrive(now).playing;
      }
      if (wantsAnimation(playing)) frame = requestAnimationFrame(tick);
    };
    const sync = () => {
      if (frame !== undefined) cancelAnimationFrame(frame);
      frame = undefined;
      if (document.hidden) return;
      const palette = paletteRef.current ?? readPalette(canvas, ctx, columns);
      draw(ctx, scope, scope.step(target.current, true, stageRef.current), palette.baseColor, palette.crestFill);
      if (wantsAnimation(Boolean(playbackRef.current))) frame = requestAnimationFrame(tick);
    };
    wake.current = () => {
      if (document.hidden) return;
      const palette = paletteRef.current ?? readPalette(canvas, ctx, columns);
      if (motion.matches) {
        if (frame !== undefined) {
          cancelAnimationFrame(frame);
          frame = undefined;
        }
        draw(ctx, scope, scope.step(target.current, true, stageRef.current), palette.baseColor, palette.crestFill);
      } else if (frame === undefined && wantsAnimation(Boolean(playbackRef.current))) {
        frame = requestAnimationFrame(tick);
      } else if (frame === undefined) {
        draw(ctx, scope, scope.step(target.current, true, stageRef.current), palette.baseColor, palette.crestFill);
      }
    };
    sync();
    document.addEventListener('visibilitychange', sync);
    motion.addEventListener('change', sync);
    return () => {
      wake.current = undefined;
      if (frame !== undefined) cancelAnimationFrame(frame);
      document.removeEventListener('visibilitychange', sync);
      motion.removeEventListener('change', sync);
    };
  }, [artwork, size, columns, rows]);

  return (
    <span
      className={'voice-wave ' + className}
      aria-hidden="true"
      data-size={size}
      data-artwork={artwork}
      data-stage={artwork ? 'artwork' : stage}
      data-sound={!artwork && value > 0}
    >
      <canvas ref={ref} width={columns * 12} height={rows * 12} />
    </span>
  );
}
