import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";

interface DesktopFrame {
  seq: number;
  jpeg: string;
  cursor: [number, number] | null;
}

function paint(canvas: HTMLCanvasElement, image: HTMLImageElement, cursor: DesktopFrame["cursor"]) {
  if (canvas.width !== image.naturalWidth || canvas.height !== image.naturalHeight) {
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
  }
  const ctx = canvas.getContext("2d", { alpha: false });
  if (!ctx) throw new Error("无法显示工作机桌面");
  ctx.drawImage(image, 0, 0);
  if (!cursor) return;
  ctx.save();
  ctx.translate(cursor[0] * canvas.width, cursor[1] * canvas.height);
  const pointer = new Path2D("M0 0 L16 13 H10 L14 21 L10 23 L6 15 L0 20 Z");
  ctx.fillStyle = "white";
  ctx.strokeStyle = "black";
  ctx.lineWidth = 1.5;
  ctx.fill(pointer);
  ctx.stroke(pointer);
  ctx.restore();
}

export function DesktopWindow() {
  const canvas = useRef<HTMLCanvasElement>(null);
  useEffect(() => {
    let cancelled = false;
    let timer: number;
    let after = 0;
    async function next() {
      try {
        const frame = await invoke<DesktopFrame | null>("desktop_frame", { after });
        if (cancelled) return;
        if (frame) {
          const image = new Image();
          image.src = "data:image/jpeg;base64," + frame.jpeg;
          await image.decode();
          if (cancelled || !canvas.current) return;
          paint(canvas.current, image, frame.cursor);
          after = frame.seq;
          await invoke("desktop_rendered", { seq: after });
        }
        if (!cancelled) timer = window.setTimeout(next, 15);
      } catch {
        if (!cancelled) {
          await invoke("desktop_rendered", { seq: 0 }).catch(() => console.debug("无屏会话结束"));
        }
      }
    }
    void next();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, []);
  return <canvas ref={canvas} className="remote-desktop" aria-label="工作机桌面" />;
}
