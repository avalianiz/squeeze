/**
 * Motion for the squeeze mark. While a video encodes, the logo's arcs fight to
 * crush the bar and it pushes back, giving a little more as progress climbs.
 * When the video is done they win: wrap into a circle, implode, and burst into
 * particles.
 *
 * Shapes are redrawn instead of CSS-transformed. Transforms put each stroke on
 * its own GPU layer, which left dark hairlines at fractional display scaling.
 */

export const PARTICLE_COUNT = 16;
export const FINALE_SECONDS = 1.75;

export type SqueezeParts = {
  top: SVGPathElement;
  bottom: SVGPathElement;
  bar: SVGPathElement;
  particles: SVGPathElement[];
};

export type Pose = {
  /** Half-width of an arc. */
  x: number;
  /** Distance of the arc's ends and middle from the center line. */
  ends: number;
  mid: number;
  /** 1/3 draws the logo's curve, 1 draws half a circle. */
  round: number;
  arcWeight: number;
  /** Half-length of the bar. 0 is a dot. */
  bar: number;
  barWeight: number;
  /** How far the arcs are twisted against each other. */
  twist: number;
  /** Sideways tremble of the bar. */
  shake: number;
};

type Ease = (n: number) => number;

const sine: Ease = (n) => (1 - Math.cos(Math.PI * n)) / 2;
const inCubic: Ease = (n) => n ** 3;
const outCubic: Ease = (n) => 1 - (1 - n) ** 3;
const inOutCubic: Ease = (n) =>
  n < 0.5 ? 4 * n ** 3 : 1 - (2 - 2 * n) ** 3 / 2;
const spring: Ease = (n) => 1 - Math.exp(-5 * n) * Math.cos(11 * n);

const lerp = (a: number, b: number, n: number) => a + (b - a) * n;
const span = (t: number, from: number, to: number) =>
  Math.min(1, Math.max(0, (t - from) / (to - from)));

function pose(
  x: number,
  ends: number,
  mid: number,
  round: number,
  arcWeight: number,
  bar: number,
  barWeight: number,
): Pose {
  return { x, ends, mid, round, arcWeight, bar, barWeight, twist: 0, shake: 0 };
}

function mix(a: Pose, b: Pose, n: number): Pose {
  const out = { ...a };
  for (const key of Object.keys(out) as (keyof Pose)[]) {
    out[key] = lerp(a[key], b[key], n);
  }
  return out;
}

const REST = pose(9.5, 9.5, 4.75, 1 / 3, 2, 9.5, 2);
// Between efforts, and at full effort, late in the encode.
const TIRED_REST = pose(8.9, 7.8, 4.3, 0.35, 2.1, 7.2, 2.3);
const PRESS = pose(8.6, 6.2, 3.1, 0.36, 2.2, 6.6, 2.5);
const LATE_PRESS = pose(7.6, 4.7, 2.95, 0.42, 2.4, 3.6, 3.1);

// Finale.
const CRUSH = pose(7.2, 4.2, 2.9, 0.44, 2.5, 2.6, 3.3);
const CIRCLE = pose(5.8, 0, 5.8, 1, 2.2, 0, 3.8);
const SWELL = pose(6.8, 0, 6.8, 1, 2, 0, 3.2);
const DOT = pose(1, 0, 1, 1, 2.6, 0, 4.6);
const BLAST = pose(9.5, 0, 9.5, 1, 0, 0, 0);

/** Effort through one attempt: 0 is resting, 1 is pushing as hard as it can. */
const ATTEMPT: { at: number; effort: number; ease: Ease }[] = [
  { at: 0, effort: 0, ease: sine },
  { at: 0.4, effort: -0.28, ease: sine }, // breathe in
  { at: 0.62, effort: 0.72, ease: inCubic }, // shove
  { at: 0.74, effort: 0.5, ease: outCubic }, // it bounces back
  { at: 1.55, effort: 1, ease: sine }, // lean in and strain
  { at: 2, effort: 0.12, ease: spring }, // the bar wins
  { at: 2.2, effort: 0.8, ease: inCubic }, // try again
  { at: 2.75, effort: 0.95, ease: sine },
  { at: 3.3, effort: 0, ease: spring },
  { at: 3.5, effort: 0, ease: sine },
];
const ATTEMPT_SECONDS = 3.5;

function effortAt(seconds: number): number {
  const t =
    ((seconds % ATTEMPT_SECONDS) + ATTEMPT_SECONDS) % ATTEMPT_SECONDS;
  const next = ATTEMPT.findIndex((key) => key.at > t);
  if (next < 1) {
    return 0;
  }
  const a = ATTEMPT[next - 1];
  const b = ATTEMPT[next];
  return lerp(a.effort, b.effort, b.ease(span(t, a.at, b.at)));
}

/** The fight, `seconds` in. `progress` is 0 to 1. */
export function strugglePose(seconds: number, progress: number): Pose {
  const rest = mix(REST, TIRED_REST, progress);
  const press = mix(PRESS, LATE_PRESS, progress);
  const effort = effortAt(seconds);
  const out = mix(rest, press, effort);

  // The bar reacts a beat late, which is what makes it feel springy.
  const bar = mix(rest, press, effortAt(Math.max(0, seconds - 0.05)));
  out.bar = bar.bar;
  out.barWeight = bar.barWeight;

  // Effort that isn't getting anywhere comes out as trembling and twisting.
  const strain = span(effort, 0.5, 1) * lerp(0.6, 1, progress);
  out.shake = Math.sin(seconds * 88) * 0.4 * strain;
  out.twist =
    (Math.sin(seconds * 7) * 0.7 + Math.sin(seconds * 71) * 0.2) * strain;
  return out;
}

/** The ending, `seconds` in, picking up from wherever the fight was. */
export function finalePose(seconds: number, from: Pose): Pose {
  const step = (a: Pose, b: Pose, start: number, end: number, ease: Ease) =>
    mix(a, b, ease(span(seconds, start, end)));
  if (seconds < 0.22) return step(from, CRUSH, 0, 0.22, inOutCubic);
  if (seconds < 0.54) return step(CRUSH, CIRCLE, 0.22, 0.54, inOutCubic);
  if (seconds < 0.74) return step(CIRCLE, SWELL, 0.54, 0.74, outCubic);
  if (seconds < BURST_AT) return step(SWELL, DOT, 0.74, BURST_AT, inCubic);
  return step(DOT, BLAST, BURST_AT, BURST_AT + 0.13, outCubic);
}

const BURST_AT = 0.9;

function show(el: SVGElement, weight: number) {
  el.setAttribute("stroke-width", Math.max(0, weight).toFixed(2));
  el.setAttribute("visibility", weight > 0.05 ? "visible" : "hidden");
}

function drawArc(el: SVGPathElement, p: Pose, side: 1 | -1) {
  const n = (v: number) => v.toFixed(2);
  const ctrlX = p.x * p.round;
  const ctrlY = ((4 * p.mid - p.ends) / 3) * side;
  const endY = p.ends * side;
  const tilt = p.twist * side;
  el.setAttribute(
    "d",
    `M${n(-p.x)} ${n(endY - tilt)}C${n(-ctrlX)} ${n(ctrlY)} ${n(ctrlX)} ${n(ctrlY)} ${n(p.x)} ${n(endY + tilt)}`,
  );
  show(el, p.arcWeight);
}

export function drawPose(parts: SqueezeParts, p: Pose) {
  drawArc(parts.top, p, -1);
  drawArc(parts.bottom, p, 1);
  // A zero-length line has no round caps in some engines.
  const half = Math.max(0.01, p.bar);
  parts.bar.setAttribute(
    "d",
    `M${(p.shake - half).toFixed(2)} 0H${(p.shake + half).toFixed(2)}`,
  );
  show(parts.bar, p.barWeight);
}

/** Repeatable 0-1 noise, so a particle keeps its path for the whole burst. */
function noise(n: number) {
  const v = Math.sin(n * 127.1) * 43758.5453;
  return v - Math.floor(v);
}

/** `seed` gives each burst its own spread. */
export function drawParticles(
  parts: SqueezeParts,
  seconds: number,
  seed: number,
) {
  const age = seconds - BURST_AT;
  const count = parts.particles.length;
  parts.particles.forEach((el, i) => {
    const r = (k: number) => noise(seed + i * 3.7 + k * 11.3);
    const n = span(age, 0, 0.42 + 0.4 * r(1));
    if (age <= 0 || n >= 1) {
      show(el, 0);
      return;
    }
    const angle = ((i + 0.8 * r(2)) / count) * Math.PI * 2;
    const reach = 10 + 9 * r(3);
    const at = (k: number) => {
      const d = lerp(3.5, reach, 1 - (1 - k) ** 4);
      // Wide rather than tall, to fit the button, and falling a little.
      return `${(Math.cos(angle) * d * 1.25).toFixed(2)} ${(Math.sin(angle) * d * 0.85 + 4 * k * k).toFixed(2)}`;
    };
    // Streaks at first, then specks.
    el.setAttribute("d", `M${at(Math.max(0, n - 0.035))}L${at(n + 0.001)}`);
    show(el, (1.1 + 1.3 * r(4)) * (1 - n));
  });
}
