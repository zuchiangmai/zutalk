import { useEffect, useRef, useState } from 'react';
import { useSource } from '../bus/source';
import { resolvedThemeSource } from '../bus/channel';
import { barScale } from '../bus/monitor';

const rest = barScale(0);
const grids = {
  compact: { columns: 43, rows: 13 },
  feature: { columns: 61, rows: 27 },
  button: { columns: 27, rows: 15 },
};
type WaveSize = keyof typeof grids;
const frameMs = 1000 / 30;
const substepsPerFrame = 4;
const substepSec = 1 / (30 * substepsPerFrame);
const tau = Math.PI * 2;
const leadHistoryLength = 8;
const echoHistoryLength = 10;
const tailFrames = 24;
const adaptiveBaselinePeak = 0.48;
const leadSpatialFreq = [2.1, 3.7, 6.1] as const;
const leadHarmonicSpeed = [0.85, 1.35, 2.05] as const;
const leadHarmonicWeight = [0.52, 0.3, 0.18] as const;
const echoSpatialFreq = [1.65, 3.05, 5.1] as const;
const echoHarmonicSpeed = [0.66, 1.05, 1.62] as const;
const echoHarmonicWeight = [0.54, 0.29, 0.17] as const;
const leadInitialPhase = [0.15, 0.9, 1.8] as const;
const echoInitialPhase = [0.35, 1.15, 2.2] as const;

export function voiceAmplitude(level: number) {
  if (!Number.isFinite(level) || level <= rest) return 0;
  const normalized = (level - rest) / (1 - rest);
  return Math.min(1, normalized ** 0.46);
}

/** Each sample travels from the middle to the two ends across an independent primary and softer trailing trace. */
export class VoiceScope {
  private leadHistory = new Float32Array(leadHistoryLength);
  private echoHistory = new Float32Array(echoHistoryLength);
  private leadHead: Float32Array;
  private leadTail: Float32Array;
  private echoHead: Float32Array;
  private echoTail: Float32Array;
  private leadY: Float32Array;
  private echoY: Float32Array;
  private leadAmpColumn: Float32Array;
  private echoAmpColumn: Float32Array;
  private taperColumn: Float32Array;
  private light: Float32Array;
  readonly fresh: Float32Array;
  readonly leadShare: Float32Array;
  readonly columns: number;
  readonly rows: number;
  private leadPhases = Float32Array.from(leadInitialPhase);
  private echoPhases = Float32Array.from(echoInitialPhase);
  private leadPhase = 0;
  private echoPhase = 0;
  private leadEnvelope = 0;
  private leadSpring = 0;
  private leadVelocity = 0;
  private echoEnvelope = 0;
  private echoSpring = 0;
  private echoVelocity = 0;
  private reservoir = 0;
  private energy = 0;
  private previousDrive = 0;
  private impulse = 0;
  private recentPeak = adaptiveBaselinePeak;
  private tail = 0;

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

  get settled() {
    return this.tail === 0;
  }

  private clearState() {
    this.leadHistory.fill(0);
    this.echoHistory.fill(0);
    this.leadHead.fill(0);
    this.leadTail.fill(0);
    this.echoHead.fill(0);
    this.echoTail.fill(0);
    this.leadPhases.set(leadInitialPhase);
    this.echoPhases.set(echoInitialPhase);
    this.leadPhase = 0;
    this.echoPhase = 0;
    this.leadEnvelope = 0;
    this.leadSpring = 0;
    this.leadVelocity = 0;
    this.echoEnvelope = 0;
    this.echoSpring = 0;
    this.echoVelocity = 0;
    this.reservoir = 0;
    this.energy = 0;
    this.previousDrive = 0;
    this.impulse = 0;
    this.recentPeak = adaptiveBaselinePeak;
  }

  step(volume: number, immediate = false) {
    const input = Number.isFinite(volume) ? Math.max(0, Math.min(1, volume)) : 0;
    const { columns, rows } = this;
    const center = (columns - 1) / 2;
    const mid = (rows - 1) / 2;
    if (immediate) {
      this.clearState();
      this.leadHistory.fill(input);
      this.echoHistory.fill(input * 0.86);
      this.leadEnvelope = input;
      this.leadSpring = input;
      this.echoEnvelope = input * 0.86;
      this.echoSpring = input * 0.86;
    } else {
      this.leadHistory.copyWithin(1, 0, leadHistoryLength - 1);
      this.echoHistory.copyWithin(1, 0, echoHistoryLength - 1);
      const peakGain = 1 + 0.88 * Math.max(0, 1 - this.recentPeak);
      const drive = input > 0 ? Math.min(1, input * peakGain) : 0;
      const rise = Math.max(0, drive - this.previousDrive);
      this.previousDrive = drive;
      this.impulse = Math.min(0.28, this.impulse * 0.52 + rise * 0.34);

      const leadOmega = tau * 6.8;
      const echoOmega = tau * 5.7;
      for (let s = 0; s < substepsPerFrame; s++) {
        const h = substepSec;
        if (input > this.recentPeak) {
          this.recentPeak += (input - this.recentPeak) * (1 - Math.exp(-h / 0.045));
        } else {
          this.recentPeak += (adaptiveBaselinePeak - this.recentPeak) * (1 - Math.exp(-h / 2.6));
        }
        const leadTau = drive > this.leadEnvelope ? 0.012 : 0.095;
        this.leadEnvelope += (drive - this.leadEnvelope) * (1 - Math.exp(-h / leadTau));
        this.leadVelocity += (-leadOmega * leadOmega * (this.leadSpring - this.leadEnvelope) - 2 * 0.55 * leadOmega * this.leadVelocity) * h;
        this.leadSpring = Math.max(0, Math.min(1.12, this.leadSpring + this.leadVelocity * h));

        const echoTarget = drive * 0.9;
        const echoTau = echoTarget > this.echoEnvelope ? 0.018 : 0.165;
        this.echoEnvelope += (echoTarget - this.echoEnvelope) * (1 - Math.exp(-h / echoTau));
        this.echoVelocity += (-echoOmega * echoOmega * (this.echoSpring - this.echoEnvelope) - 2 * 0.58 * echoOmega * this.echoVelocity) * h;
        this.echoSpring = Math.max(0, Math.min(1.04, this.echoSpring + this.echoVelocity * h));

        this.reservoir += (1.8 * this.leadEnvelope * this.leadEnvelope - this.reservoir / 1.5) * h;
        this.energy = 1 - Math.exp(-this.reservoir * 1.45);
        const leadPace = 0.6 + 1.15 * Math.min(1, this.leadEnvelope * 1.6);
        const echoPace = 0.46 + 0.92 * Math.min(1, this.echoEnvelope * 1.6);
        const turn = h * tau * (0.24 + 0.34 * this.energy + 0.18 * this.leadEnvelope);
        this.leadPhase = (this.leadPhase + turn) % tau;
        this.echoPhase = (this.echoPhase + 0.82 * turn) % tau;
        for (let c = 0; c < 3; c++) {
          this.leadPhases[c] = (this.leadPhases[c] + h * tau * leadHarmonicSpeed[c] * 0.4 * leadPace) % tau;
          this.echoPhases[c] = (this.echoPhases[c] + h * tau * echoHarmonicSpeed[c] * 0.34 * echoPace) % tau;
        }
      }
      const onsetBoost = input > 0 ? this.impulse * (1 - this.leadSpring * 0.45) : 0;
      this.leadHistory[0] = Math.min(1, Math.max(this.leadSpring, drive * 0.76) + onsetBoost);
      this.echoHistory[0] = Math.min(1, Math.max(this.echoSpring, drive * 0.56));
    }
    this.tail = input > 0 ? tailFrames : immediate ? 0 : Math.max(0, this.tail - 1);
    if (this.settled && input === 0) {
      this.clearState();
    }

    const half = mid - 0.05;
    for (let x = 0; x < columns; x++) {
      const u = (x - center) / center;
      const absU = Math.abs(u);
      const taper = (1 - u * u) ** 1.5;
      this.taperColumn[x] = taper;

      const leadDelay = absU * (leadHistoryLength - 2.01);
      const leadIdx = Math.floor(leadDelay);
      const la = this.leadHistory[leadIdx] + (this.leadHistory[leadIdx + 1] - this.leadHistory[leadIdx]) * (leadDelay - leadIdx);
      const echoDelay = absU * (echoHistoryLength - 2.01);
      const echoIdx = Math.floor(echoDelay);
      const ea = this.echoHistory[echoIdx] + (this.echoHistory[echoIdx + 1] - this.echoHistory[echoIdx]) * (echoDelay - echoIdx);
      this.leadAmpColumn[x] = la;
      this.echoAmpColumn[x] = ea;

      let leadHarmonic = 0;
      let echoHarmonic = 0;
      for (let c = 0; c < 3; c++) {
        leadHarmonic += leadHarmonicWeight[c] * Math.cos(leadSpatialFreq[c] * u * Math.PI * 0.65 - this.leadPhases[c]);
        echoHarmonic += echoHarmonicWeight[c] * Math.cos(echoSpatialFreq[c] * u * Math.PI * 0.65 - this.echoPhases[c]);
      }
      const leadHelix = Math.cos(4.7 * u - this.leadPhase);
      const echoHelix = Math.cos(3.8 * u - this.echoPhase + 0.34);
      const leadWave = 0.74 * leadHelix + 0.26 * leadHarmonic;
      const echoWave = 0.72 * echoHelix + 0.28 * echoHarmonic;
      const leadGain = la * (0.76 + 0.38 * la);
      const echoGain = ea * (0.89 + 0.24 * ea);
      this.leadY[x] = -half * Math.tanh(1.18 * leadGain * leadWave) * taper;
      this.echoY[x] = half * Math.tanh(1.14 * echoGain * echoWave) * taper;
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
      const leadWidth = 0.68 + (0.5 + mid * 0.048) * Math.sqrt(la * taper);
      const echoWidth = 0.62 + (0.45 + mid * 0.04) * Math.sqrt(ea * taper);
      const endFade = 0.14 + 0.86 * Math.sqrt(taper);
      const leadSlopeAttenuation = 0.58 + 0.42 / Math.sqrt(1 + 0.22 * leadSlope * leadSlope);
      const echoSlopeAttenuation = 0.56 + 0.44 / Math.sqrt(1 + 0.22 * echoSlope * echoSlope);
      const leadBright = Math.min(1, (0.44 + 0.62 * Math.sqrt(la)) * endFade * leadSlopeAttenuation);
      const echoBright = Math.min(0.73, (0.31 + 0.57 * Math.sqrt(ea)) * endFade * echoSlopeAttenuation);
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
        const leadInstant = leadBright * (0.86 * leadBeam + 0.14 * Math.exp(-0.26 * leadFocus));
        const echoInstant = echoBright * (0.88 * echoBeam + 0.12 * Math.exp(-0.3 * echoFocus));
        this.leadHead[dot] = Math.max(this.leadHead[dot] * 0.56, leadCore);
        this.leadTail[dot] = Math.max(this.leadTail[dot] * 0.7, leadCore);
        this.echoHead[dot] = Math.max(this.echoHead[dot] * 0.84, echoCore);
        this.echoTail[dot] = Math.max(this.echoTail[dot] * 0.89, echoCore);
        const lead = Math.min(1, Math.max(leadInstant, this.leadHead[dot], 0.4 * this.leadTail[dot]));
        const echo = Math.min(1, Math.max(echoInstant, this.echoHead[dot], 0.78 * this.echoTail[dot]));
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
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, (0.17 + 0.14 * glow ** 0.65) * (0.78 + 0.22 * f), 0, tau);
    ctx.fill();
  }
  ctx.fillStyle = crestFill;
  for (let i = 0; i < light.length; i++) {
    const glow = light[i];
    if (glow < 0.018) continue;
    const f = fresh[i];
    if (leadShare[i] * (0.45 + 0.55 * f) < 0.56) continue;
    ctx.globalAlpha = glow ** (1.08 - 0.18 * f);
    ctx.beginPath();
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, (0.21 + 0.18 * glow ** 0.62) * (0.88 + 0.12 * f), 0, tau);
    ctx.fill();
  }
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
export function VoiceWave({ level = 0, size = 'compact', active = true, artwork = false, className = '' }: {
  level?: number;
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
  const wake = useRef<() => void>(undefined);
  useEffect(() => {
    target.current = value;
    wake.current?.();
  }, [value]);

  useEffect(() => {
    const canvas = ref.current;
    if (!canvas || typeof CanvasRenderingContext2D === 'undefined') return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const scope = new VoiceScope(size);
    const style = getComputedStyle(canvas);
    const baseColor = style.color;
    const crestColor = style.getPropertyValue('--wave-crest').trim() || baseColor;
    const crestFill = ctx.createLinearGradient(0, 0, columns, 0);
    crestFill.addColorStop(0, baseColor);
    crestFill.addColorStop(0.5, crestColor);
    crestFill.addColorStop(1, baseColor);
    ctx.setTransform(canvas.width / columns, 0, 0, canvas.height / rows, 0, 0);
    if (artwork || !active) {
      draw(ctx, scope, scope.step(artwork ? 0.93 : 0, true), baseColor, crestFill);
      return;
    }
    const motion = window.matchMedia('(prefers-reduced-motion: reduce)');
    let frame: number | undefined;
    let last = 0;
    const tick = (now: number) => {
      frame = undefined;
      if (now - last >= frameMs - 1) {
        last = now;
        draw(ctx, scope, scope.step(target.current), baseColor, crestFill);
      }
      if (!scope.settled || target.current > 0) frame = requestAnimationFrame(tick);
    };
    const sync = () => {
      if (frame !== undefined) cancelAnimationFrame(frame);
      frame = undefined;
      if (document.hidden) return;
      draw(ctx, scope, scope.step(target.current, true), baseColor, crestFill);
      if (!motion.matches && target.current > 0) frame = requestAnimationFrame(tick);
    };
    wake.current = () => {
      if (document.hidden) return;
      if (motion.matches) draw(ctx, scope, scope.step(target.current, true), baseColor, crestFill);
      else if (frame === undefined) frame = requestAnimationFrame(tick);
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
  }, [active, artwork, size, theme, columns, rows]);

  return (
    <span className={'voice-wave ' + className} aria-hidden="true" data-size={size} data-artwork={artwork} data-sound={!artwork && value > 0}>
      <canvas ref={ref} width={columns * 12} height={rows * 12} />
    </span>
  );
}
