import { useEffect, useRef } from "react";
import { invoke } from "@tauri-apps/api/core";
import "../components/desktop-mode.css";

const FRAME_HEADER_BYTES = 20;
const CURSOR_RECONCILE_IDLE_MS = 80;

function computeContentRect(frameW: number, frameH: number) {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  if (frameW <= 0 || frameH <= 0 || vw <= 0 || vh <= 0) {
    return { offsetX: 0, offsetY: 0, renderW: vw, renderH: vh };
  }
  const scale = Math.min(vw / frameW, vh / frameH);
  const renderW = frameW * scale;
  const renderH = frameH * scale;
  return {
    offsetX: (vw - renderW) * 0.5,
    offsetY: (vh - renderH) * 0.5,
    renderW,
    renderH,
  };
}

function nextAnimationFrame(): Promise<void> {
  return new Promise((resolve) => {
    window.requestAnimationFrame(() => resolve());
  });
}

export function DesktopWindow() {
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const cursorRef = useRef<SVGSVGElement>(null);

  useEffect(() => {
    let cancelled = false;
    let frameW = 0;
    let frameH = 0;
    let cursorX = 0;
    let cursorY = 0;
    let cursorVisible = false;

    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d", { alpha: false, desynchronized: true }) ?? null;

    function applyCursorTransform() {
      const el = cursorRef.current;
      if (!el) return;
      if (!cursorVisible || frameW <= 0 || frameH <= 0) {
        el.style.opacity = "0";
        return;
      }
      const { offsetX, offsetY, renderW, renderH } = computeContentRect(frameW, frameH);
      const px = offsetX + cursorX * renderW - 1;
      const py = offsetY + cursorY * renderH - 1;
      el.style.opacity = "1";
      el.style.transform = `translate3d(${px}px, ${py}px, 0)`;
    }

    function setCursor(nx: number, ny: number) {
      cursorX = nx;
      cursorY = ny;
      cursorVisible = true;
      applyCursorTransform();
    }

    function hideCursor() {
      cursorVisible = false;
      applyCursorTransform();
    }

    function clearStage() {
      hideCursor();
      if (canvas && ctx && canvas.width > 0 && canvas.height > 0) {
        ctx.fillStyle = "black";
        ctx.fillRect(0, 0, canvas.width, canvas.height);
      }
    }

    const onResize = () => applyCursorTransform();
    window.addEventListener("resize", onResize);

    async function runSession(sessionId: string) {
      let sessionEnded = false;
      let cursorStarted = false;
      let lastLocalCursorAt = 0;
      let after = 0;
      let rendered = 0;

      const startCursorLoop = () => {
        if (cursorStarted) return;
        cursorStarted = true;
        void (async () => {
          let afterSeq = 0;
          while (!cancelled && !sessionEnded) {
            try {
              const buf = await invoke<ArrayBuffer>("desktop_cursor", {
                id: sessionId,
                afterSeq,
              });
              if (cancelled || sessionEnded) break;
              if (buf.byteLength >= 12) {
                const view = new DataView(buf);
                afterSeq = view.getUint32(0, true);
                const nx = view.getFloat32(4, true);
                const ny = view.getFloat32(8, true);
                lastLocalCursorAt = performance.now();
                setCursor(nx, ny);
              }
              await nextAnimationFrame();
            } catch {
              break;
            }
          }
        })();
      };

      while (!cancelled) {
        let buf: ArrayBuffer;
        try {
          buf = await invoke<ArrayBuffer>("desktop_frame", {
            id: sessionId,
            after,
            rendered,
          });
        } catch {
          sessionEnded = true;
          return;
        }
        if (cancelled) {
          sessionEnded = true;
          return;
        }
        if (buf.byteLength <= FRAME_HEADER_BYTES) {
          continue;
        }

        const view = new DataView(buf);
        const seq = Number(view.getBigUint64(0, true));
        const hasCursor = (view.getUint8(8) & 1) !== 0;
        const cx = view.getFloat32(12, true);
        const cy = view.getFloat32(16, true);
        const jpegSlice = new Uint8Array(buf, FRAME_HEADER_BYTES);

        try {
          const bitmap = await createImageBitmap(new Blob([jpegSlice], { type: "image/jpeg" }));
          try {
            if (cancelled || !canvas || !ctx) {
              sessionEnded = true;
              return;
            }
            if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
              canvas.width = bitmap.width;
              canvas.height = bitmap.height;
              frameW = bitmap.width;
              frameH = bitmap.height;
            }
            ctx.drawImage(bitmap, 0, 0);
          } finally {
            bitmap.close();
          }
        } catch {
          sessionEnded = true;
          if (!cancelled) {
            await invoke("desktop_rendered", { id: sessionId, seq: 0 }).catch(() =>
              console.debug("无屏会话结束"),
            );
          }
          return;
        }

        const localIdle = performance.now() - lastLocalCursorAt >= CURSOR_RECONCILE_IDLE_MS;
        if (hasCursor) {
          if (localIdle || !cursorVisible) {
            setCursor(cx, cy);
          }
        } else if (localIdle) {
          hideCursor();
        }

        after = seq;
        rendered = seq;
        startCursorLoop();
      }
    }

    async function loopSessions() {
      let lastSessionId = "";
      while (!cancelled) {
        let sessionId: string;
        try {
          sessionId = await invoke<string>("desktop_wait_session", { afterId: lastSessionId });
        } catch {
          return;
        }
        if (cancelled) return;
        lastSessionId = sessionId;
        await runSession(sessionId);
        clearStage();
      }
    }

    void loopSessions();

    return () => {
      cancelled = true;
      window.removeEventListener("resize", onResize);
    };
  }, []);

  return (
    <div className="remote-desktop-stage">
      <canvas ref={canvasRef} className="remote-desktop" aria-label="工作机桌面" />
      <svg
        ref={cursorRef}
        className="remote-desktop-cursor"
        viewBox="0 0 24 28"
        aria-hidden="true"
      >
        <path
          d="M1 1 L17 14 H11 L15 22 L11 24 L7 16 L1 21 Z"
          fill="white"
          stroke="black"
          strokeWidth="1.5"
          strokeLinejoin="round"
        />
      </svg>
    </div>
  );
}
