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

export function voiceAmplitude(level: number) {
  if (!Number.isFinite(level) || level <= rest) return 0;
  const normalized = (level - rest) / (1 - rest);
  return Math.min(1, Math.max(0, (normalized - 0.1) * 1.4));
}

/** Each sample travels from the middle to the two ends. Only the last 200 ms of display levels are kept. */
export class VoiceScope {
  private history = new Float32Array(7);
  private light: Float32Array;
  readonly columns: number;
  readonly rows: number;
  private phase = 0;
  private tail = 0;

  constructor(size: WaveSize = 'compact') {
    this.columns = grids[size].columns;
    this.rows = grids[size].rows;
    this.light = new Float32Array(this.columns * this.rows);
  }

  get settled() {
    return this.tail === 0;
  }

  step(volume: number, immediate = false) {
    const { columns, rows } = this;
    const center = (columns - 1) / 2;
    const mid = (rows - 1) / 2;
    if (immediate) {
      this.history.fill(volume);
      this.light.fill(0);
      this.phase = 0;
    } else {
      this.history.copyWithin(1, 0, 6);
      const previous = this.history[0];
      this.history[0] += (volume - previous) * (volume > previous ? 0.8 : 0.39);
      this.phase = (this.phase + 0.075 + this.history[0] * 0.29) % (Math.PI * 20);
    }
    this.tail = volume > 0 ? 23 : immediate ? 0 : Math.max(0, this.tail - 1);
    if (this.settled && volume === 0) {
      this.history.fill(0);
      this.light.fill(0);
    }
    for (let x = 0; x < columns; x++) {
      const u = (x - center) / center;
      const delay = Math.abs(u) * 5.99;
      const index = Math.floor(delay);
      const a = this.history[index] + (this.history[index + 1] - this.history[index]) * (delay - index);
      const taper = (1 - u * u) ** 2;
      const spread = mid * taper * a;
      const carrier = Math.cos(6.2 * u - this.phase);
      const first = spread * (0.78 * carrier + 0.22 * Math.sin(13 * u + 1.4 * this.phase));
      const second = spread * (-0.78 * carrier + 0.22 * Math.sin(10 * u - 1.7 * this.phase));
      const brightness = (0.5 + 0.66 * a) * (0.14 + 0.86 * Math.sqrt(taper));
      for (let y = 0; y < rows; y++) {
        const dy = y - mid;
        const distance = Math.min(Math.abs(dy - first), Math.abs(dy - second));
        const focus = distance * distance;
        const intensity = brightness * (0.8 * Math.exp(-1.6 * focus) + 0.2 * Math.exp(-0.22 * focus));
        const dot = y * columns + x;
        this.light[dot] = Math.max(this.light[dot] * 0.69, Math.min(1, intensity));
      }
    }
    return this.light;
  }
}

function draw(ctx: CanvasRenderingContext2D, scope: VoiceScope, light: Float32Array) {
  const { columns, rows } = scope;
  ctx.clearRect(0, 0, columns, rows);
  for (let i = 0; i < light.length; i++) {
    const glow = light[i];
    if (glow < 0.015) continue;
    ctx.globalAlpha = glow;
    ctx.beginPath();
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, 0.22 + 0.22 * glow, 0, Math.PI * 2);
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
    const gradient = ctx.createLinearGradient(0, 0, columns, 0);
    gradient.addColorStop(0, style.color);
    gradient.addColorStop(0.5, style.getPropertyValue('--wave-crest').trim() || style.color);
    gradient.addColorStop(1, style.color);
    ctx.fillStyle = gradient;
    ctx.setTransform(canvas.width / columns, 0, 0, canvas.height / rows, 0, 0);
    if (artwork || !active) {
      draw(ctx, scope, scope.step(artwork ? 0.93 : 0, true));
      return;
    }
    const motion = window.matchMedia('(prefers-reduced-motion: reduce)');
    let frame: number | undefined;
    let last = 0;
    const tick = (now: number) => {
      frame = undefined;
      if (now - last >= frameMs - 1) {
        last = now;
        draw(ctx, scope, scope.step(target.current));
      }
      if (!scope.settled || target.current > 0) frame = requestAnimationFrame(tick);
    };
    const sync = () => {
      if (frame !== undefined) cancelAnimationFrame(frame);
      frame = undefined;
      if (document.hidden) return;
      draw(ctx, scope, scope.step(target.current, true));
      if (!motion.matches && target.current > 0) frame = requestAnimationFrame(tick);
    };
    wake.current = () => {
      if (document.hidden) return;
      if (motion.matches) draw(ctx, scope, scope.step(target.current, true));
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
