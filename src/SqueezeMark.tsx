import { useEffect, useRef } from "react";
import {
  drawParticles,
  drawPose,
  finalePose,
  PARTICLE_COUNT,
  strugglePose,
} from "./squeezeMotion";

/** The logo's strokes, fighting to squeeze the bar until the video is done. */
export function SqueezeMark({
  progress,
  finishing,
}: {
  /** 0 to 100. */
  progress: number;
  /** Plays the ending, after which nothing is left on screen. */
  finishing: boolean;
}) {
  const svgRef = useRef<SVGSVGElement>(null);
  const live = useRef({ progress, finishing });
  live.current = { progress, finishing };

  useEffect(() => {
    const svg = svgRef.current;
    if (!svg) {
      return;
    }
    const [top, bottom, bar, ...particles] = svg.querySelectorAll("path");
    const parts = { top, bottom, bar, particles };
    const seed = Math.random() * 100;

    let shown = live.current.progress / 100;
    let pose = strugglePose(0, shown);
    drawPose(parts, pose);
    drawParticles(parts, 0, seed);
    if (window.matchMedia("(prefers-reduced-motion: reduce)").matches) {
      return;
    }

    const start = performance.now();
    let finaleStart: number | null = null;
    let frame = requestAnimationFrame(function tick(now) {
      if (live.current.finishing) {
        finaleStart ??= now;
        const seconds = (now - finaleStart) / 1000;
        drawPose(parts, finalePose(seconds, pose));
        drawParticles(parts, seconds, seed);
      } else {
        // Progress arrives in jumps.
        shown += (live.current.progress / 100 - shown) * 0.05;
        pose = strugglePose(Math.max(0, now - start) / 1000, shown);
        drawPose(parts, pose);
      }
      frame = requestAnimationFrame(tick);
    });
    return () => cancelAnimationFrame(frame);
  }, []);

  return (
    <svg
      ref={svgRef}
      className="squeeze-mark"
      viewBox="-16 -16 32 32"
      aria-hidden="true"
    >
      {Array.from({ length: 3 + PARTICLE_COUNT }, (_, i) => (
        <path key={i} />
      ))}
    </svg>
  );
}
