import { useEffect, useRef, useState } from 'react';
import { barScale } from '../bus/monitor';

const rest = barScale(0);
const columns = 43;
const rows = 9;
const center = (columns - 1) / 2;
const mid = (rows - 1) / 2;
const frameMs = 1000 / 30;

export function voiceAmplitude(level: number) {
  if (!Number.isFinite(level) || level <= rest) return 0;
  return Math.min(1, Math.pow((level - rest) / (1 - rest), 0.7));
}

/** Each sample travels from the middle to the two ends. Only the last 200 ms of display levels are kept. */
export class VoiceScope {
  private history = new Float32Array(7);
  private light = new Float32Array(columns * rows);
  private phase = 0;
  private tail = 0;

  get settled() {
    return this.tail === 0;
  }

  step(volume: number, immediate = false) {
    if (immediate) {
      this.history.fill(volume);
      this.light.fill(0);
      this.phase = 0;
    } else {
      this.history.copyWithin(1, 0, 6);
      const previous = this.history[0];
      this.history[0] += (volume - previous) * (volume > previous ? 0.64 : 0.32);
      this.phase = (this.phase + 0.09 + this.history[0] * 0.24) % (Math.PI * 20);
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
      const carrier = Math.cos(6 * u - this.phase);
      const first = spread * (0.72 * carrier + 0.28 * Math.sin(13 * u + 1.4 * this.phase));
      const second = spread * (-0.78 * carrier + 0.22 * Math.cos(10 * u - 1.7 * this.phase));
      const brightness = (0.35 + 0.6 * a) * (0.3 + 0.7 * taper);
      for (let y = 0; y < rows; y++) {
        const dy = y - mid;
        const distance = Math.min(Math.abs(dy - first), Math.abs(dy - second));
        const intensity = brightness * Math.exp(-1.45 * distance * distance);
        const dot = y * columns + x;
        this.light[dot] = Math.max(this.light[dot] * 0.72, intensity);
      }
    }
    return this.light;
  }
}

function draw(ctx: CanvasRenderingContext2D, light: Float32Array, artwork: boolean) {
  ctx.clearRect(0, 0, columns, rows);
  ctx.fillStyle = artwork ? '#74dabe' : '#eff6ff';
  for (let i = 0; i < light.length; i++) {
    const glow = light[i];
    ctx.globalAlpha = Math.min(1, (artwork ? 0.035 : 0.11) + glow);
    ctx.beginPath();
    ctx.arc(i % columns + 0.5, Math.floor(i / columns) + 0.5, 0.27 + 0.15 * glow, 0, Math.PI * 2);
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
export function VoiceWave({ level, active = true, artwork = false, className = '' }: {
  level: number;
  active?: boolean;
  artwork?: boolean;
  className?: string;
}) {
  const ref = useRef<HTMLCanvasElement>(null);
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
    const scope = new VoiceScope();
    ctx.setTransform(canvas.width / columns, 0, 0, canvas.height / rows, 0, 0);
    if (artwork || !active) {
      draw(ctx, scope.step(target.current, true), artwork);
      return;
    }
    const motion = window.matchMedia('(prefers-reduced-motion: reduce)');
    let frame: number | undefined;
    let last = 0;
    const tick = (now: number) => {
      frame = undefined;
      if (now - last >= frameMs - 1) {
        last = now;
        draw(ctx, scope.step(target.current), false);
      }
      if (!scope.settled || target.current > 0) frame = requestAnimationFrame(tick);
    };
    const sync = () => {
      if (frame !== undefined) cancelAnimationFrame(frame);
      frame = undefined;
      if (document.hidden) return;
      draw(ctx, scope.step(target.current, true), false);
      if (!motion.matches && target.current > 0) frame = requestAnimationFrame(tick);
    };
    wake.current = () => {
      if (document.hidden) return;
      if (motion.matches) draw(ctx, scope.step(target.current, true), false);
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
  }, [active, artwork]);

  return (
    <span className={'voice-wave ' + className} aria-hidden="true" data-sound={!artwork && value > 0}>
      <canvas ref={ref} width={columns * 8} height={rows * 8} />
    </span>
  );
}
