import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import "../components/desktop-mode.css";

const PACKET_HEADER_BYTES = 36;
const PATCH_RECT_BYTES = 16;
const CURSOR_HEADER_BYTES = 16;
const CURSOR_FLAG_NATIVE = 1;
const CURSOR_SHAPE_HIDDEN = 13;
const CURSOR_SHAPE_CUSTOM = 14;
const KIND_H264 = 1;
const KIND_JPEG = 2;
const KIND_HEARTBEAT = 3;
const KIND_PATCH = 4;
const FLAG_HAS_CURSOR = 1;
const FLAG_KEY_OR_STILL = 2;

const STANDARD_CSS_CURSORS: readonly string[] = [
  "default", // 0: Default
  "text", // 1: Text (I-beam)
  "pointer", // 2: Pointer (hand)
  "crosshair", // 3: Crosshair
  "wait", // 4: Wait
  "progress", // 5: Progress
  "move", // 6: Move
  "ns-resize", // 7: NsResize
  "ew-resize", // 8: EwResize
  "nwse-resize", // 9: NwseResize
  "nesw-resize", // 10: NeswResize
  "not-allowed", // 11: NotAllowed
  "help", // 12: Help
  "none", // 13: Hidden
];

function bytesToBase64(bytes: Uint8Array): string {
  let bin = "";
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    const slice = bytes.subarray(i, Math.min(i + chunk, bytes.length));
    bin += String.fromCharCode(...slice);
  }
  return btoa(bin);
}

function decodeCursorShapeCss(shapeKind: number, view: DataView, buf: ArrayBuffer): string {
  if (shapeKind === CURSOR_SHAPE_CUSTOM && buf.byteLength > CURSOR_HEADER_BYTES + 8) {
    const hx = view.getUint16(CURSOR_HEADER_BYTES, true);
    const hy = view.getUint16(CURSOR_HEADER_BYTES + 2, true);
    const pngBytes = new Uint8Array(buf, CURSOR_HEADER_BYTES + 8);
    if (pngBytes.byteLength > 0) {
      return `url("data:image/png;base64,${bytesToBase64(pngBytes)}") ${hx} ${hy}, default`;
    }
  }
  return STANDARD_CSS_CURSORS[shapeKind] ?? "default";
}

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

function toHexByte(n: number): string {
  return n.toString(16).padStart(2, "0");
}

/**
 * Scan an H.264 Annex-B buffer for an SPS NAL unit (type 7) and build the exact
 * WebCodecs `avc1.PPCCLL` codec string so hardware decoders never reject profile/level.
 */
function extractAvcCodecFromAnnexB(data: Uint8Array): string {
  const len = data.length;
  for (let i = 0; i + 7 < len; i++) {
    if (data[i] === 0 && data[i + 1] === 0) {
      let nalStart = -1;
      if (data[i + 2] === 1) {
        nalStart = i + 3;
      } else if (data[i + 2] === 0 && data[i + 3] === 1) {
        nalStart = i + 4;
      }
      if (nalStart > 0 && nalStart + 3 < len) {
        const nalType = data[nalStart] & 0x1f;
        if (nalType === 7) {
          const profile = data[nalStart + 1];
          const constraints = data[nalStart + 2];
          const level = data[nalStart + 3];
          return `avc1.${toHexByte(profile)}${toHexByte(constraints)}${toHexByte(level)}`;
        }
        i = nalStart;
      }
    }
  }
  return "avc1.640033";
}

async function detectH264DecoderSupport(): Promise<boolean> {
  if (
    typeof window === "undefined" ||
    typeof VideoDecoder !== "function" ||
    typeof EncodedVideoChunk !== "function"
  ) {
    return false;
  }
  const candidates = ["avc1.640033", "avc1.4d0032", "avc1.42e01f"];
  for (const codec of candidates) {
    try {
      const res = await VideoDecoder.isConfigSupported({
        codec,
        codedWidth: 1920,
        codedHeight: 1080,
        hardwareAcceleration: "prefer-hardware",
        optimizeForLatency: true,
      });
      if (res.supported) return true;
    } catch {
      // Try next profile / software preference
    }
    try {
      const res = await VideoDecoder.isConfigSupported({
        codec,
        codedWidth: 1920,
        codedHeight: 1080,
        optimizeForLatency: true,
      });
      if (res.supported) return true;
    } catch {
      // Continue
    }
  }
  return false;
}

function measurePhysicalBudget(): { maxWidth: number; maxHeight: number } {
  // Always request native workstation resolution (up to 4K 3840x2160) so 2K/4K/Retina
  // desktops are streamed 1:1 original quality without pre-downscaling blur.
  return { maxWidth: 3840, maxHeight: 2160 };
}

function parseDisplayIndex(): number {
  const hash = window.location.hash;
  const q = hash.indexOf("?");
  if (q < 0) return 0;
  const raw = new URLSearchParams(hash.slice(q + 1)).get("display");
  const n = raw ? Number.parseInt(raw, 10) : 0;
  return Number.isFinite(n) && n >= 0 && n < 4 ? n : 0;
}

interface DesktopNotice {
  id: number;
  title: string;
  body: string;
}

export function DesktopWindow() {
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const cursorRef = useRef<SVGSVGElement>(null);
  const [notice, setNotice] = useState<DesktopNotice | null>(null);

  useEffect(() => {
    const displayIndex = parseDisplayIndex();
    if (displayIndex !== 0) return;
    let seq = 0;
    let timer: number | null = null;
    const unlisten = listen<{ title: string; body: string }>(
      "crosslink://desktop-notice",
      (ev) => {
        const id = ++seq;
        setNotice({ id, title: ev.payload.title, body: ev.payload.body });
        if (timer !== null) {
          window.clearTimeout(timer);
        }
        timer = window.setTimeout(() => {
          setNotice((cur) => (cur?.id === id ? null : cur));
          timer = null;
        }, 5500);
      },
    );
    return () => {
      if (timer !== null) {
        window.clearTimeout(timer);
      }
      unlisten.then((fn) => fn());
    };
  }, []);

  useEffect(() => {
    const displayIndex = parseDisplayIndex();
    let cancelled = false;
    let frameW = 0;
    let frameH = 0;
    let cursorX = 0;
    let cursorY = 0;
    let cursorVisible = false;
    let currentStageCursor = "default";

    const canvas = canvasRef.current;
    const ctx = canvas?.getContext("2d", { alpha: false, desynchronized: true }) ?? null;

    function applyStageCursor(cssCursor: string) {
      if (cssCursor === currentStageCursor) return;
      currentStageCursor = cssCursor;
      const stage = stageRef.current;
      if (stage) {
        stage.style.cursor = cssCursor;
      }
      if (canvas) {
        canvas.style.cursor = cssCursor;
      }
    }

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

    function ensureCanvasSize(w: number, h: number) {
      if (!canvas) return;
      if (canvas.width !== w || canvas.height !== h) {
        canvas.width = w;
        canvas.height = h;
        frameW = w;
        frameH = h;
        applyCursorTransform();
      }
    }

    function clearStage() {
      hideCursor();
      applyStageCursor("default");
      setNotice(null);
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
      let hasLocalCursor = false;
      let nativeCursorActive = false;
      let after = 0;
      let rendered = 0;
      let firstVisualDrawn = false;
      let requestKeyframeNext = false;
      let decoderErrorCount = 0;

      const decState: {
        decoder: VideoDecoder | null;
        configuredKey: string;
        waitingForKey: boolean;
      } = {
        decoder: null,
        configuredKey: "",
        waitingForKey: true,
      };
      let lastH264SubmittedTs = -1;
      let stillBarrierTs = -1;
      let firstFrameResolver: (() => void) | null = null;

      const closeDecoder = () => {
        const d = decState.decoder;
        if (d) {
          try {
            if (d.state !== "closed") {
              d.close();
            }
          } catch {
            // Ignore cleanup errors
          }
          decState.decoder = null;
        }
        decState.configuredKey = "";
        decState.waitingForKey = true;
      };

      const createDecoder = () => {
        closeDecoder();
        decState.decoder = new VideoDecoder({
          output: (vf: VideoFrame) => {
            try {
              if (cancelled || sessionEnded || !canvas || !ctx) return;
              // Never let an older queued H.264 frame overwrite a newer 4:4:4 sharp still frame.
              if (stillBarrierTs >= 0 && vf.timestamp <= stillBarrierTs) {
                return;
              }
              const w = vf.displayWidth || vf.codedWidth;
              const h = vf.displayHeight || vf.codedHeight;
              if (w > 0 && h > 0) {
                ensureCanvasSize(w, h);
                ctx.drawImage(vf, 0, 0, w, h);
                firstVisualDrawn = true;
                if (firstFrameResolver) {
                  const res = firstFrameResolver;
                  firstFrameResolver = null;
                  res();
                }
              }
            } finally {
              vf.close();
            }
          },
          error: () => {
            closeDecoder();
            decoderErrorCount += 1;
            if (decoderErrorCount >= 3) {
              h264Broken = true;
            }
            requestKeyframeNext = true;
            if (firstFrameResolver) {
              const res = firstFrameResolver;
              firstFrameResolver = null;
              res();
            }
          },
        });
      };

      const ensureDecoderConfigured = async (codec: string, w: number, h: number) => {
        const key = `${codec}:${w}x${h}`;
        if (!decState.decoder || decState.decoder.state === "closed") {
          createDecoder();
        }
        const d = decState.decoder;
        if (d && d.state === "configured" && decState.configuredKey === key) {
          return true;
        }
        if (!d) return false;
        const hwConfig: VideoDecoderConfig = {
          codec,
          codedWidth: w,
          codedHeight: h,
          hardwareAcceleration: "prefer-hardware",
          optimizeForLatency: true,
        };
        try {
          const check = await VideoDecoder.isConfigSupported(hwConfig);
          if (check.supported) {
            d.configure(hwConfig);
            decState.configuredKey = key;
            return true;
          }
        } catch {
          // Fallback to software-capable VideoDecoder config
        }
        const swConfig: VideoDecoderConfig = {
          codec,
          codedWidth: w,
          codedHeight: h,
          optimizeForLatency: true,
        };
        try {
          d.configure(swConfig);
          decState.configuredKey = key;
          return true;
        } catch {
          closeDecoder();
          return false;
        }
      };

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
                displayIndex,
              });
              if (cancelled || sessionEnded) break;
              if (buf.byteLength >= CURSOR_HEADER_BYTES) {
                const view = new DataView(buf);
                afterSeq = view.getUint32(0, true);
                const nx = view.getFloat32(4, true);
                const ny = view.getFloat32(8, true);
                const curFlags = view.getUint8(12);
                const shapeKind = view.getUint8(13);
                const isNative = (curFlags & CURSOR_FLAG_NATIVE) !== 0;
                hasLocalCursor = true;
                if (isNative) {
                  // Windows Host native hardware cursor mode (0ms latency): hide the fake SVG
                  // and apply the live remote Windows cursor shape directly to the OS cursor.
                  nativeCursorActive = true;
                  hideCursor();
                  applyStageCursor(decodeCursorShapeCss(shapeKind, view, buf));
                } else {
                  nativeCursorActive = false;
                  applyStageCursor("none");
                  if (shapeKind === CURSOR_SHAPE_HIDDEN || nx < 0 || ny < 0) {
                    hideCursor();
                  } else {
                    setCursor(nx, ny);
                  }
                }
              }
            } catch {
              break;
            }
          }
        })();
      };

      try {
        while (!cancelled) {
          let buf: ArrayBuffer;
          const askKf = requestKeyframeNext;
          const confirmSeq = rendered;
          requestKeyframeNext = false;
          rendered = 0;
          try {
            buf = await invoke<ArrayBuffer>("desktop_frame", {
              id: sessionId,
              after,
              rendered: confirmSeq,
              requestKeyframe: askKf,
              displayIndex,
            });
          } catch {
            sessionEnded = true;
            return;
          }
          if (cancelled) {
            sessionEnded = true;
            return;
          }
          if (buf.byteLength < PACKET_HEADER_BYTES) {
            continue;
          }

          const view = new DataView(buf);
          const seq = Number(view.getBigUint64(0, true));
          const kind = view.getUint8(8);
          const flags = view.getUint8(9);
          const hasCursor = (flags & FLAG_HAS_CURSOR) !== 0;
          const isKeyOrStill = (flags & FLAG_KEY_OR_STILL) !== 0;
          const width = view.getUint32(12, true);
          const height = view.getUint32(16, true);
          const tsUs = Number(view.getBigUint64(20, true));
          const cx = view.getFloat32(28, true);
          const cy = view.getFloat32(32, true);
          const payload = new Uint8Array(buf, PACKET_HEADER_BYTES);

          if (kind === KIND_H264) {
            if (payload.byteLength === 0) {
              after = seq;
              continue;
            }
            if (isKeyOrStill) {
              const codec = extractAvcCodecFromAnnexB(payload);
              const ok = await ensureDecoderConfigured(codec, width, height);
              if (!ok) {
                requestKeyframeNext = true;
                after = seq;
                continue;
              }
              decState.waitingForKey = false;
            } else if (
              decState.waitingForKey ||
              !decState.decoder ||
              decState.decoder.state !== "configured"
            ) {
              requestKeyframeNext = true;
              after = seq;
              continue;
            }

            const activeDec = decState.decoder;
            if (activeDec && activeDec.state === "configured") {
              // If the GPU decoder queue severely backs up, request a clean IDR rather than building latency.
              if (activeDec.decodeQueueSize > 10 && !isKeyOrStill) {
                closeDecoder();
                requestKeyframeNext = true;
                after = seq;
                continue;
              }
              const waitFirst = !firstVisualDrawn
                ? new Promise<void>((resolve) => {
                    firstFrameResolver = resolve;
                    window.setTimeout(resolve, 1200);
                  })
                : null;
              try {
                lastH264SubmittedTs = tsUs;
                activeDec.decode(
                  new EncodedVideoChunk({
                    type: isKeyOrStill ? "key" : "delta",
                    timestamp: tsUs,
                    data: payload,
                  }),
                );
                if (waitFirst) {
                  await waitFirst;
                }
              } catch {
                closeDecoder();
                requestKeyframeNext = true;
                after = seq;
                continue;
              }
            }
          } else if (kind === KIND_JPEG) {
            if (payload.byteLength === 0) {
              after = seq;
              continue;
            }
            try {
              const bitmap = await createImageBitmap(
                new Blob([payload], { type: "image/jpeg" }),
              );
              try {
                if (cancelled || !canvas || !ctx) {
                  sessionEnded = true;
                  return;
                }
                ensureCanvasSize(bitmap.width, bitmap.height);
                ctx.drawImage(bitmap, 0, 0);
                firstVisualDrawn = true;
                if (isKeyOrStill && lastH264SubmittedTs >= 0) {
                  stillBarrierTs = lastH264SubmittedTs;
                }
              } finally {
                bitmap.close();
              }
            } catch {
              sessionEnded = true;
              if (!cancelled) {
                await invoke("desktop_rendered", { id: sessionId, seq: 0, displayIndex }).catch(() =>
                  console.debug("无屏会话结束"),
                );
              }
              return;
            }
          } else if (kind === KIND_PATCH) {
            if (payload.byteLength <= PATCH_RECT_BYTES) {
              after = seq;
              continue;
            }
            const patchX = view.getUint32(PACKET_HEADER_BYTES, true);
            const patchY = view.getUint32(PACKET_HEADER_BYTES + 4, true);
            const patchW = view.getUint32(PACKET_HEADER_BYTES + 8, true);
            const patchH = view.getUint32(PACKET_HEADER_BYTES + 12, true);
            const imgSlice = new Uint8Array(buf, PACKET_HEADER_BYTES + PATCH_RECT_BYTES);
            const mime = isKeyOrStill ? "image/png" : "image/jpeg";
            try {
              const bitmap = await createImageBitmap(new Blob([imgSlice], { type: mime }));
              try {
                if (cancelled || !canvas || !ctx) {
                  sessionEnded = true;
                  return;
                }
                ensureCanvasSize(width, height);
                ctx.drawImage(bitmap, patchX, patchY, patchW, patchH);
                firstVisualDrawn = true;
                if (lastH264SubmittedTs >= 0) {
                  stillBarrierTs = lastH264SubmittedTs;
                }
              } finally {
                bitmap.close();
              }
            } catch {
              requestKeyframeNext = true;
              after = seq;
              continue;
            }
          } else if (kind === KIND_HEARTBEAT) {
            // Keepalive / cursor-only packet; never confirms initial paint before a visual frame.
          }

          // Once the Host local cursor / native hardware cursor stream is active, keep it as the
          // single source of truth so delayed remote frame cursor samples never pull or flash SVG.
          if (!hasLocalCursor && !nativeCursorActive) {
            if (hasCursor && !navigator.userAgent.includes("Windows")) {
              applyStageCursor("none");
              setCursor(cx, cy);
            } else {
              hideCursor();
            }
          }

          after = seq;
          if (firstVisualDrawn) {
            rendered = seq;
            startCursorLoop();
          }
        }
      } finally {
        sessionEnded = true;
        closeDecoder();
      }
    }

    let h264Broken = false;

    async function loopSessions() {
      const detectedH264 = await detectH264DecoderSupport();
      let lastSessionId = "";
      while (!cancelled) {
        const { maxWidth, maxHeight } = measurePhysicalBudget();
        let sessionId: string;
        try {
          sessionId = await invoke<string>("desktop_wait_session", {
            afterId: lastSessionId,
            supportsH264: detectedH264 && !h264Broken,
            maxWidth,
            maxHeight,
            displayIndex,
          });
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
    <div ref={stageRef} className="remote-desktop-stage">
      <canvas ref={canvasRef} className="remote-desktop" aria-label="工作机桌面" />
      {notice && (
        <div className="remote-desktop-notice" role="alert">
          <span className="remote-desktop-notice-icon" aria-hidden="true">⚠</span>
          <div className="remote-desktop-notice-copy">
            <strong>{notice.title}</strong>
            <span>{notice.body}</span>
          </div>
        </div>
      )}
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
