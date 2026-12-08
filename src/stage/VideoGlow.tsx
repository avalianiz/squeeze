import { useEffect, useRef, type RefObject } from "react";

const FRAME_MS = 100;
/** Frames to keep painting after a pause, until the colors settle. */
const SETTLE_FRAMES = 25;
const SOFTEN = [-5, 0, 5];

/**
 * Fills the window with the soft colors of whatever the video is showing.
 *
 * The softening happens on a tiny canvas that gets stretched. A CSS blur looks
 * the same but has to redo the whole window on every frame.
 */
export function VideoGlow({
  videoRef,
  src,
}: {
  videoRef: RefObject<HTMLVideoElement | null>;
  src: string;
}) {
  const canvasRef = useRef<HTMLCanvasElement>(null);

  useEffect(() => {
    const video = videoRef.current;
    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d");
    if (!video || !canvas || !ctx) {
      return;
    }
    ctx.clearRect(0, 0, canvas.width, canvas.height);
    ctx.imageSmoothingQuality = "high";

    const tiny = document.createElement("canvas");
    tiny.width = 16;
    tiny.height = 9;
    const tinyCtx = tiny.getContext("2d")!;
    tinyCtx.imageSmoothingQuality = "medium";
    // Ignored by engines that don't have it; the glow is just less vivid.
    tinyCtx.filter = "saturate(1.5)";
    // Each frame is laid on thinly, so cuts melt into each other.
    tinyCtx.globalAlpha = 0.22;

    let timer = 0;
    let left = 0;
    function paint() {
      if (video!.readyState >= 2 && !document.hidden) {
        tinyCtx.drawImage(video!, 0, 0, tiny.width, tiny.height);
        const { width, height } = canvas!;
        let copies = 0;
        for (const dx of SOFTEN) {
          for (const dy of SOFTEN) {
            copies += 1;
            ctx!.globalAlpha = 1 / copies;
            ctx!.drawImage(tiny, dx - 6, dy - 6, width + 12, height + 12);
          }
        }
      }
      left = video!.paused ? left - 1 : SETTLE_FRAMES;
      if (left > 0) {
        timer = window.setTimeout(paint, FRAME_MS);
      }
    }
    // Paused videos stop painting once the colors have settled.
    function wake() {
      fit();
      left = SETTLE_FRAMES;
      window.clearTimeout(timer);
      paint();
    }
    function fit() {
      if (video!.videoWidth && video!.videoHeight) {
        video!.style.setProperty(
          "--ar",
          String(video!.videoWidth / video!.videoHeight),
        );
      }
    }
    const events = ["loadedmetadata", "loadeddata", "play", "seeked"];
    events.forEach((name) => video.addEventListener(name, wake));
    wake();
    return () => {
      window.clearTimeout(timer);
      events.forEach((name) => video.removeEventListener(name, wake));
    };
  }, [src, videoRef]);

  return (
    <div className="video-glow" aria-hidden="true">
      <canvas ref={canvasRef} width={128} height={72} />
    </div>
  );
}
