import { useEffect, useRef, type PointerEvent } from "react";

const MB = 1024 * 1024;
const HEIGHT = 64;
/** Room beside the bar for the arcs, and half the shortest bar. */
const EDGE = 30;
const SHORTEST = 54;
const SNAP_PX = 8;

const clamp = (n: number, lo: number, hi: number) =>
  Math.min(hi, Math.max(lo, n));

/** 0 when the target is comfortable, 1 when quality is about to fall apart. */
function strainFor(mb: number, seconds: number, maxHeight: number) {
  // Matches quality_floor_bps in bitrate.rs.
  const floor =
    maxHeight <= 720 ? 400_000 : maxHeight <= 1080 ? 800_000 : 1_200_000;
  const bps = Math.max(1, (mb * MB * 8) / Math.max(0.1, seconds) - 144_000);
  return clamp(1 - Math.log(bps / floor) / Math.log(8), 0, 1);
}

function qualityWord(strain: number) {
  if (strain < 0.35) return "Sharp";
  if (strain < 0.7) return "Good";
  if (strain < 1) return "Soft";
  return "Rough";
}

/** The target size, as a bar you squeeze between the logo's two arcs. */
export function SizeSqueezer({
  sourceBytes,
  seconds,
  maxHeight,
  presets,
  value,
  onChange,
  locked,
  blocked,
  resultLabel,
}: {
  sourceBytes: number;
  seconds: number;
  /** Output height, which decides how many bits it takes to look good. */
  maxHeight: number;
  presets: readonly number[];
  /** Target in MB. */
  value: number;
  onChange: (mb: number) => void;
  locked: boolean;
  blocked: boolean;
  /** Finished size, once there is one. */
  resultLabel: string | null;
}) {
  const boxRef = useRef<HTMLDivElement>(null);
  const svgRef = useRef<SVGSVGElement>(null);
  const labelRef = useRef<HTMLSpanElement>(null);
  const drag = useRef<{ side: number; x: number; half: number } | null>(null);
  const push = useRef(0);
  const wake = useRef(() => {});

  const sourceMb = sourceBytes / MB;
  const maxMb = Math.max(2, Math.floor(sourceMb));
  const shown = clamp(value, 1, maxMb);
  const strain = strainFor(shown, seconds, maxHeight);
  const live = useRef({ shown, strain, maxMb });
  live.current = { shown, strain, maxMb };

  const longest = () =>
    Math.max(SHORTEST + 20, (boxRef.current?.clientWidth ?? 400) / 2 - EDGE);
  // Sizes are spread by ratio, so 5 to 10 feels like 50 to 100.
  const halfFor = (mb: number) =>
    SHORTEST +
    (longest() - SHORTEST) * (Math.log(mb) / Math.log(live.current.maxMb));
  const mbFor = (half: number) => {
    const n = (half - SHORTEST) / (longest() - SHORTEST);
    return clamp(
      Math.round(live.current.maxMb ** n),
      1,
      live.current.maxMb,
    );
  };

  useEffect(() => {
    const box = boxRef.current;
    const svg = svgRef.current;
    const label = labelRef.current;
    if (!box || !svg || !label) {
      return;
    }
    const [bar, left, right] = svg.querySelectorAll("path");
    const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;

    let half = halfFor(live.current.shown);
    let halfSpeed = 0;
    let press = 0;
    let pressSpeed = 0;
    let frame = 0;
    let last = 0;

    function draw(now: number) {
      const width = box!.clientWidth;
      const mid = width / 2;
      const y = HEIGHT / 2;
      const held = drag.current != null;
      const shake =
        held && !still
          ? Math.sin(now / 13) * 1.4 * clamp(live.current.strain - 0.5, 0, 1)
          : 0;

      // Squeezed things get shorter and fatter.
      const n = clamp((half - SHORTEST) / (longest() - SHORTEST), 0, 1);
      const p = clamp(press, -0.6, 1.4);
      const t = 14 + 5 * (1 - n) + 1.5 * p;
      const h = half + shake;
      const r = Math.min(t, 12);
      const dent = 7 * p;
      const bulge = 3.5 * p;
      const f = (v: number) => v.toFixed(2);
      const pt = (dx: number, dy: number) => `${f(mid + dx)} ${f(y + dy)}`;
      bar.setAttribute(
        "d",
        `M${pt(-h + r, -t)}Q${pt(0, -t - bulge * 2)} ${pt(h - r, -t)}` +
          `Q${pt(h, -t)} ${pt(h, -t + r)}Q${pt(h - dent, 0)} ${pt(h, t - r)}Q${pt(h, t)} ${pt(h - r, t)}` +
          `Q${pt(0, t + bulge * 2)} ${pt(-h + r, t)}` +
          `Q${pt(-h, t)} ${pt(-h, t - r)}Q${pt(-h + dent, 0)} ${pt(-h, -t + r)}Q${pt(-h, -t)} ${pt(-h + r, -t)}Z`,
      );
      bar.style.setProperty("--strain", `${Math.round(clamp(live.current.strain - 0.45, 0, 0.55) * 180)}%`);

      // The arcs lean in and flatten under effort.
      const gap = 6 - 3 * clamp(p, 0, 1) - dent * 0.35;
      const reach = 23 - 2 * p;
      const curl = 13 - 5 * p;
      for (const [el, s] of [
        [left, -1],
        [right, 1],
      ] as const) {
        const apex = s * (h + gap);
        el.setAttribute(
          "d",
          `M${pt(apex + s * curl, -reach)}Q${pt(apex - s * curl, 0)} ${pt(apex + s * curl, reach)}`,
        );
      }
    }

    function tick(now: number) {
      const dt = last ? Math.min(0.032, (now - last) / 1000) : 0.016;
      last = now;
      const goal = halfFor(live.current.shown);
      const held = drag.current != null;
      const pressGoal =
        clamp(push.current, -0.4, 1) +
        (held ? 0.65 : 0.2) * live.current.strain;
      push.current *= Math.exp(-dt * 9);

      if (still) {
        half = goal;
        press = 0;
        halfSpeed = pressSpeed = 0;
      } else {
        // It drags heavier the harder it is already being squeezed.
        const stiff = held ? 620 - 260 * live.current.strain : 300;
        halfSpeed += ((goal - half) * stiff - halfSpeed * (held ? 34 : 20)) * dt;
        half += halfSpeed * dt;
        pressSpeed += ((pressGoal - press) * 260 - pressSpeed * 13) * dt;
        press += pressSpeed * dt;
      }
      draw(now);

      const moving =
        held ||
        Math.abs(goal - half) > 0.05 ||
        Math.abs(halfSpeed) > 0.5 ||
        Math.abs(pressGoal - press) > 0.004 ||
        Math.abs(pressSpeed) > 0.02;
      frame = moving ? requestAnimationFrame(tick) : 0;
    }

    wake.current = () => {
      if (!frame) {
        last = 0;
        frame = requestAnimationFrame(tick);
      }
    };
    wake.current();
    const resize = new ResizeObserver(() => {
      half = halfFor(live.current.shown);
      wake.current();
    });
    resize.observe(box);
    return () => {
      resize.disconnect();
      cancelAnimationFrame(frame);
      wake.current = () => {};
    };
    // Reads everything that changes through refs.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => wake.current(), [shown, strain, maxMb]);

  function change(mb: number) {
    if (mb !== value) {
      // A quick inward move lands as a harder squeeze.
      push.current += clamp((halfFor(shown) - halfFor(mb)) / 60, -0.5, 0.9);
      onChange(mb);
    }
  }

  function onPointerDown(e: PointerEvent<HTMLDivElement>) {
    if (locked || e.button !== 0) {
      return;
    }
    e.currentTarget.setPointerCapture(e.pointerId);
    const box = e.currentTarget.getBoundingClientRect();
    drag.current = {
      side: e.clientX < box.left + box.width / 2 ? -1 : 1,
      x: e.clientX,
      half: halfFor(shown),
    };
    wake.current();
  }

  function onPointerMove(e: PointerEvent<HTMLDivElement>) {
    const from = drag.current;
    if (!from) {
      return;
    }
    const half = from.half + (e.clientX - from.x) * from.side;
    const snap = presets.find(
      (mb) => mb <= maxMb && Math.abs(halfFor(mb) - half) < SNAP_PX,
    );
    change(snap ?? mbFor(half));
  }

  function onPointerEnd() {
    if (drag.current) {
      drag.current = null;
      wake.current();
    }
  }

  const under = value > sourceMb;
  const sizeText =
    sourceMb >= 1024
      ? `${(sourceMb / 1024).toFixed(1)} GB`
      : `${Number(sourceMb.toFixed(1))} MB`;

  return (
    <div className={`squeezer${locked ? " is-locked" : ""}`}>
      <div
        ref={boxRef}
        className="squeezer-box"
        onPointerDown={onPointerDown}
        onPointerMove={onPointerMove}
        onPointerUp={onPointerEnd}
        onPointerCancel={onPointerEnd}
      >
        <svg ref={svgRef} height={HEIGHT} aria-hidden="true">
          <path className="squeezer-bar" />
          <path className="squeezer-arc" />
          <path className="squeezer-arc" />
        </svg>
        <span ref={labelRef} className="squeezer-label" aria-hidden="true">
          {resultLabel ?? `${value} MB`}
        </span>
        {/* Real slider, for the keyboard and screen readers. */}
        <input
          type="range"
          className="squeezer-input"
          min={1}
          max={maxMb}
          step={1}
          value={shown}
          disabled={locked}
          onChange={(e) => change(Number(e.target.value))}
          aria-label="Target size"
          aria-valuetext={`${value} megabytes`}
        />
      </div>
      <div className="squeezer-caption">
        <span>{resultLabel ? `Was ${sizeText}` : `${sizeText} now`}</span>
        <span className="squeezer-presets">
          {presets.map((mb) => (
            <button
              key={mb}
              type="button"
              className={value === mb ? "is-on" : ""}
              disabled={locked || mb > sourceMb}
              aria-pressed={value === mb}
              aria-label={`${mb} megabytes`}
              onClick={() => change(mb)}
            >
              {mb}
            </button>
          ))}
        </span>
        <span>
          {resultLabel
            ? "Done"
            : under
              ? "Already smaller"
              : blocked
                ? "Too small"
                : qualityWord(strain)}
        </span>
      </div>
    </div>
  );
}
