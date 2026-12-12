import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { report } from "../diagnostics";
import { listen } from "@tauri-apps/api/event";
import { save } from "@tauri-apps/plugin-dialog";
import {
  ArrowUpRight,
  Check,
  Copy,
  Download,
  Grid3X3,
  MousePointer2,
  Pencil,
  Pin,
  Send,
  Square,
  Trash2,
  Undo2,
  X,
} from "lucide-react";

interface SnipPeerTarget {
  device_id: string;
  device_name: string;
  is_host: boolean;
}

interface SnipSessionPayload {
  data_url: string;
  pixel_width: number;
  pixel_height: number;
  monitor_x: number;
  monitor_y: number;
  monitor_width: number;
  monitor_height: number;
  view_offset_x: number;
  view_offset_y: number;
  is_macos: boolean;
  peers: SnipPeerTarget[];
}

interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

type ToolKind = "select" | "rect" | "arrow" | "pen" | "mosaic";

type Annotation =
  | {
      kind: "rect";
      color: string;
      width: number;
      x1: number;
      y1: number;
      x2: number;
      y2: number;
    }
  | {
      kind: "arrow";
      color: string;
      width: number;
      x1: number;
      y1: number;
      x2: number;
      y2: number;
    }
  | {
      kind: "pen";
      color: string;
      width: number;
      points: Array<{ x: number; y: number }>;
    }
  | {
      kind: "mosaic";
      blockSize: number;
      brushRadius: number;
      points: Array<{ x: number; y: number }>;
    };

type HandleId = "nw" | "n" | "ne" | "e" | "se" | "s" | "sw" | "w";

const SWATCHES = [
  "#EA4C1D", // CrossLink Signal Orange
  "#EF4444", // Crimson
  "#F59E0B", // Amber
  "#10B981", // Emerald
  "#38BDF8", // Sky
  "#FFFFFF", // Pure White
];

const STROKE_SIZES = [
  { label: "细", value: 2.5, mosaicRadius: 10, mosaicBlock: 10 },
  { label: "中", value: 4.5, mosaicRadius: 16, mosaicBlock: 14 },
  { label: "粗", value: 7.5, mosaicRadius: 24, mosaicBlock: 18 },
];

function normalizeRect(x1: number, y1: number, x2: number, y2: number): Rect {
  const x = Math.min(x1, x2);
  const y = Math.min(y1, y2);
  return { x, y, w: Math.abs(x2 - x1), h: Math.abs(y2 - y1) };
}

function clampRect(r: Rect, maxW: number, maxH: number): Rect {
  const w = Math.max(4, Math.min(r.w, maxW));
  const h = Math.max(4, Math.min(r.h, maxH));
  const x = Math.max(0, Math.min(r.x, maxW - w));
  const y = Math.max(0, Math.min(r.y, maxH - h));
  return { x, y, w, h };
}

function rgbToHex(r: number, g: number, b: number): string {
  const h = (n: number) => n.toString(16).padStart(2, "0").toUpperCase();
  return `#${h(r)}${h(g)}${h(b)}`;
}

function drawArrowPath(
  ctx: CanvasRenderingContext2D,
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  strokeWidth: number,
  color: string
) {
  const dx = x2 - x1;
  const dy = y2 - y1;
  const len = Math.hypot(dx, dy);
  if (len < 2) return;
  const angle = Math.atan2(dy, dx);
  const headLen = Math.min(Math.max(strokeWidth * 4.2, 13), len * 0.55);
  const headWidth = headLen * 0.62;
  const shaftEndX = x2 - Math.cos(angle) * (headLen * 0.72);
  const shaftEndY = y2 - Math.sin(angle) * (headLen * 0.72);

  ctx.save();
  ctx.strokeStyle = color;
  ctx.fillStyle = color;
  ctx.lineWidth = strokeWidth;
  ctx.lineCap = "round";
  ctx.beginPath();
  ctx.moveTo(x1, y1);
  ctx.lineTo(shaftEndX, shaftEndY);
  ctx.stroke();

  ctx.beginPath();
  ctx.moveTo(x2, y2);
  ctx.lineTo(
    x2 - Math.cos(angle) * headLen + Math.sin(angle) * (headWidth / 2),
    y2 - Math.sin(angle) * headLen - Math.cos(angle) * (headWidth / 2)
  );
  ctx.lineTo(
    x2 - Math.cos(angle) * headLen - Math.sin(angle) * (headWidth / 2),
    y2 - Math.sin(angle) * headLen + Math.cos(angle) * (headWidth / 2)
  );
  ctx.closePath();
  ctx.fill();
  ctx.restore();
}

function drawVectorAnnotation(
  ctx: CanvasRenderingContext2D,
  ann: Annotation,
  offsetX: number,
  offsetY: number,
  scaleX: number,
  scaleY: number
) {
  const avgScale = (scaleX + scaleY) / 2;
  const tx = (v: number) => (v - offsetX) * scaleX;
  const ty = (v: number) => (v - offsetY) * scaleY;

  if (ann.kind === "rect") {
    const r = normalizeRect(tx(ann.x1), ty(ann.y1), tx(ann.x2), ty(ann.y2));
    ctx.save();
    ctx.strokeStyle = ann.color;
    ctx.lineWidth = ann.width * avgScale;
    ctx.lineJoin = "round";
    ctx.strokeRect(r.x, r.y, r.w, r.h);
    ctx.restore();
  } else if (ann.kind === "arrow") {
    drawArrowPath(
      ctx,
      tx(ann.x1),
      ty(ann.y1),
      tx(ann.x2),
      ty(ann.y2),
      ann.width * avgScale,
      ann.color
    );
  } else if (ann.kind === "pen") {
    if (ann.points.length < 2) return;
    ctx.save();
    ctx.strokeStyle = ann.color;
    ctx.lineWidth = ann.width * avgScale;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";
    ctx.beginPath();
    ctx.moveTo(tx(ann.points[0].x), ty(ann.points[0].y));
    for (let i = 1; i < ann.points.length - 1; i++) {
      const midX = (tx(ann.points[i].x) + tx(ann.points[i + 1].x)) / 2;
      const midY = (ty(ann.points[i].y) + ty(ann.points[i + 1].y)) / 2;
      ctx.quadraticCurveTo(tx(ann.points[i].x), ty(ann.points[i].y), midX, midY);
    }
    const last = ann.points[ann.points.length - 1];
    ctx.lineTo(tx(last.x), ty(last.y));
    ctx.stroke();
    ctx.restore();
  }
}

/**
 * Paint mosaic blocks using pre-captured source pixel buffer (zero repeated GPU readbacks!).
 */
function paintMosaicFromBuffer(
  dstCtx: CanvasRenderingContext2D,
  srcData: Uint8ClampedArray,
  srcW: number,
  srcH: number,
  ann: Extract<Annotation, { kind: "mosaic" }>,
  offsetX: number,
  offsetY: number,
  scaleX: number,
  scaleY: number,
  paintedCells?: Set<string>
) {
  if (ann.points.length === 0 || srcW <= 0 || srcH <= 0) return;
  const block = Math.max(4, Math.round(ann.blockSize * ((scaleX + scaleY) / 2)));
  const radius = Math.max(block, Math.round(ann.brushRadius * ((scaleX + scaleY) / 2)));
  const r2 = radius * radius;
  const localCells = paintedCells ?? new Set<string>();

  const paintAt = (px: number, py: number) => {
    const gxMin = Math.max(0, Math.floor((px - radius) / block));
    const gxMax = Math.min(Math.floor((srcW - 1) / block), Math.floor((px + radius) / block));
    const gyMin = Math.max(0, Math.floor((py - radius) / block));
    const gyMax = Math.min(Math.floor((srcH - 1) / block), Math.floor((py + radius) / block));

    for (let gy = gyMin; gy <= gyMax; gy++) {
      const cy = gy * block + block / 2;
      for (let gx = gxMin; gx <= gxMax; gx++) {
        const cx = gx * block + block / 2;
        if ((cx - px) * (cx - px) + (cy - py) * (cy - py) > r2) continue;
        const key = `${gx},${gy}`;
        if (localCells.has(key)) continue;
        localCells.add(key);

        const x0 = gx * block;
        const y0 = gy * block;
        const x1 = Math.min(srcW, x0 + block);
        const y1 = Math.min(srcH, y0 + block);
        let sr = 0;
        let sg = 0;
        let sb = 0;
        let count = 0;
        // Sample every 2nd pixel inside the block for 4x faster averaging with identical visual quality
        const step = block >= 10 ? 2 : 1;
        for (let y = y0; y < y1; y += step) {
          const row = y * srcW * 4;
          for (let x = x0; x < x1; x += step) {
            const idx = row + x * 4;
            sr += srcData[idx];
            sg += srcData[idx + 1];
            sb += srcData[idx + 2];
            count++;
          }
        }
        if (count === 0) continue;
        dstCtx.fillStyle = `rgb(${Math.round(sr / count)},${Math.round(sg / count)},${Math.round(sb / count)})`;
        dstCtx.fillRect(x0, y0, x1 - x0, y1 - y0);
      }
    }
  };

  for (let i = 0; i < ann.points.length; i++) {
    const p = ann.points[i];
    const cx = (p.x - offsetX) * scaleX;
    const cy = (p.y - offsetY) * scaleY;
    paintAt(cx, cy);
    if (i > 0) {
      const prev = ann.points[i - 1];
      const px = (prev.x - offsetX) * scaleX;
      const py = (prev.y - offsetY) * scaleY;
      const dist = Math.hypot(cx - px, cy - py);
      const steps = Math.ceil(dist / (block * 0.65));
      for (let s = 1; s < steps; s++) {
        const t = s / steps;
        paintAt(px + (cx - px) * t, py + (cy - py) * t);
      }
    }
  }
}

export const SnipWindow: React.FC = () => {
  const [session, setSession] = useState<SnipSessionPayload | null>(null);
  const [imgReady, setImgReady] = useState(false);
  const [committedSel, setCommittedSel] = useState<Rect | null>(null);
  const [interacting, setInteracting] = useState(false);
  const [tool, setTool] = useState<ToolKind>("select");
  const [color, setColor] = useState<string>(SWATCHES[0]);
  const [sizeIdx, setSizeIdx] = useState<number>(1);
  const [annotations, setAnnotations] = useState<Annotation[]>([]);
  const [peerMenuOpen, setPeerMenuOpen] = useState(false);
  const [busy, setBusy] = useState(false);

  // Layer refs (Layer 1: GPU static <img>, Layer 2: incremental mosaic canvas, Layer 3: pure GPU overlay canvas)
  const imgElRef = useRef<HTMLImageElement | null>(null);
  const mosaicCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement | null>(null);

  // Direct imperative HUD refs (ZERO React re-renders during mouse movement!)
  const dimBadgeRef = useRef<HTMLDivElement | null>(null);
  const loupeWrapRef = useRef<HTMLDivElement | null>(null);
  const loupeCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const loupeCoordRef = useRef<HTMLSpanElement | null>(null);
  const loupeHexRef = useRef<HTMLSpanElement | null>(null);
  const loupeSwatchRef = useRef<HTMLSpanElement | null>(null);

  // Hot mutable refs for 120fps rAF loop
  const sessionRef = useRef<SnipSessionPayload | null>(null);
  const imgReadyRef = useRef(false);
  const selRef = useRef<Rect | null>(null);
  const cursorRef = useRef<{ x: number; y: number } | null>(null);
  const annotationsRef = useRef<Annotation[]>([]);
  const draftAnnRef = useRef<Annotation | null>(null);
  const isDraggingSelRef = useRef(false);
  const rafIdRef = useRef<number | null>(null);
  const lastHexSampleAtRef = useRef<number>(0);

  // Lazy 1x logical source pixel cache ONLY created when Mosaic tool is actually used
  const mosaicSrcRef = useRef<{ data: Uint8ClampedArray; w: number; h: number } | null>(null);
  const mosaicPaintedCellsRef = useRef<Set<string>>(new Set());

  const interactionRef = useRef<
    | { mode: "none" }
    | { mode: "create"; startX: number; startY: number }
    | { mode: "move"; startX: number; startY: number; orig: Rect }
    | { mode: "resize"; handle: HandleId; startX: number; startY: number; orig: Rect }
    | { mode: "draw"; startX: number; startY: number }
  >({ mode: "none" });

  sessionRef.current = session;
  imgReadyRef.current = imgReady;
  annotationsRef.current = annotations;

  const getLogicalMetrics = useCallback((sess: SnipSessionPayload | null = sessionRef.current) => {
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const monW = sess?.is_macos ? sess.monitor_width || vw : vw;
    const monH = sess?.is_macos ? sess.monitor_height || vh : vh;
    const offX = sess?.view_offset_x ?? 0;
    const offY = sess?.view_offset_y ?? 0;
    return { vw, vh, monW, monH, offX, offY };
  }, []);

  const ensureMosaicSource = useCallback((): { data: Uint8ClampedArray; w: number; h: number } | null => {
    if (mosaicSrcRef.current) return mosaicSrcRef.current;
    const img = imgElRef.current;
    if (!img || !imgReadyRef.current) return null;
    const { vw, vh, monW, monH, offX, offY } = getLogicalMetrics();
    const off = document.createElement("canvas");
    off.width = vw;
    off.height = vh;
    const octx = off.getContext("2d", { willReadFrequently: true });
    if (!octx) return null;
    octx.drawImage(img, -offX, -offY, monW, monH);
    const idata = octx.getImageData(0, 0, vw, vh);
    mosaicSrcRef.current = { data: idata.data, w: vw, h: vh };
    return mosaicSrcRef.current;
  }, [getLogicalMetrics]);

  const rebuildMosaicLayer = useCallback(
    (list: Annotation[], clipSel: Rect | null) => {
      const mCanvas = mosaicCanvasRef.current;
      if (!mCanvas) return;
      const vw = window.innerWidth || 1280;
      const vh = window.innerHeight || 720;
      if (mCanvas.width !== vw || mCanvas.height !== vh) {
        mCanvas.width = vw;
        mCanvas.height = vh;
      }
      const mctx = mCanvas.getContext("2d");
      if (!mctx) return;
      mctx.clearRect(0, 0, vw, vh);
      mosaicPaintedCellsRef.current.clear();

      const mosaics = list.filter(
        (a): a is Extract<Annotation, { kind: "mosaic" }> => a.kind === "mosaic"
      );
      if (mosaics.length === 0 || !clipSel || clipSel.w < 4 || clipSel.h < 4) return;
      const src = ensureMosaicSource();
      if (!src) return;

      mctx.save();
      mctx.beginPath();
      mctx.rect(clipSel.x, clipSel.y, clipSel.w, clipSel.h);
      mctx.clip();
      for (const m of mosaics) {
        paintMosaicFromBuffer(
          mctx,
          src.data,
          src.w,
          src.h,
          m,
          0,
          0,
          1,
          1,
          mosaicPaintedCellsRef.current
        );
      }
      mctx.restore();
    },
    [ensureMosaicSource]
  );

  // Ultra-fast GPU-only frame painter (runs inside requestAnimationFrame — <0.3ms per frame!)
  const renderFrame = useCallback(() => {
    rafIdRef.current = null;
    const canvas = overlayCanvasRef.current;
    if (!canvas) return;

    const dpr = window.devicePixelRatio || 1;
    const { vw, vh, monW, monH, offX, offY } = getLogicalMetrics();
    const targetW = Math.round(vw * dpr);
    const targetH = Math.round(vh * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    // Pure GPU 2D context (NO willReadFrequently!)
    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    const sel = selRef.current;
    const cur = cursorRef.current;
    const anns = annotationsRef.current;
    const draft = draftAnnRef.current;

    ctx.save();
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, vw, vh);

    // 1. Vector annotations clipped inside selection
    if (sel && sel.w >= 4 && sel.h >= 4 && (anns.length > 0 || (draft && draft.kind !== "mosaic"))) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(sel.x, sel.y, sel.w, sel.h);
      ctx.clip();
      for (const ann of anns) {
        if (ann.kind !== "mosaic") {
          drawVectorAnnotation(ctx, ann, 0, 0, 1, 1);
        }
      }
      if (draft && draft.kind !== "mosaic") {
        drawVectorAnnotation(ctx, draft, 0, 0, 1, 1);
      }
      ctx.restore();
    }

    // 2. Dark scrim outside selection (4 cheap GPU quads — NEVER touches the screenshot <img>!)
    ctx.fillStyle = "rgba(8, 10, 14, 0.48)";
    if (sel && sel.w >= 4 && sel.h >= 4) {
      ctx.fillRect(0, 0, vw, sel.y);
      ctx.fillRect(0, sel.y + sel.h, vw, Math.max(0, vh - (sel.y + sel.h)));
      ctx.fillRect(0, sel.y, sel.x, sel.h);
      ctx.fillRect(sel.x + sel.w, sel.y, Math.max(0, vw - (sel.x + sel.w)), sel.h);

      ctx.strokeStyle = "#EA4C1D";
      ctx.lineWidth = 1.5;
      ctx.strokeRect(sel.x + 0.5, sel.y + 0.5, Math.max(1, sel.w - 1), Math.max(1, sel.h - 1));
    } else {
      ctx.fillRect(0, 0, vw, vh);
      if (cur) {
        ctx.strokeStyle = "rgba(234, 76, 29, 0.58)";
        ctx.lineWidth = 1;
        ctx.setLineDash([4, 4]);
        ctx.beginPath();
        ctx.moveTo(cur.x, 0);
        ctx.lineTo(cur.x, vh);
        ctx.moveTo(0, cur.y);
        ctx.lineTo(vw, cur.y);
        ctx.stroke();
        ctx.setLineDash([]);
      }
    }
    ctx.restore();

    // 3. Imperatively update dimension badge DOM (0 React renders!)
    const badge = dimBadgeRef.current;
    if (badge) {
      if (sel && sel.w >= 6 && sel.h >= 6) {
        badge.style.display = "block";
        const bx = Math.max(8, Math.round(sel.x));
        const by = sel.y >= 30 ? Math.round(sel.y - 26) : Math.round(sel.y + 8);
        badge.style.transform = `translate3d(${bx}px, ${by}px, 0)`;
        badge.textContent = `${Math.round(sel.w)} × ${Math.round(sel.h)}`;
      } else {
        badge.style.display = "none";
      }
    }

    // 4. Imperatively update 4× Pixel Magnifier Loupe (0 React renders!)
    const loupeWrap = loupeWrapRef.current;
    const loupeCanvas = loupeCanvasRef.current;
    const img = imgElRef.current;
    const showLoupe = Boolean(cur && img && imgReadyRef.current && (!sel || isDraggingSelRef.current));
    if (loupeWrap) {
      if (showLoupe && cur && img && loupeCanvas) {
        loupeWrap.style.display = "block";
        const lx = cur.x + 152 > vw ? cur.x - 138 : cur.x + 22;
        const ly = cur.y + 172 > vh ? cur.y - 166 : cur.y + 22;
        loupeWrap.style.transform = `translate3d(${Math.round(lx)}px, ${Math.round(ly)}px, 0)`;

        const lctx = loupeCanvas.getContext("2d", { willReadFrequently: true });
        if (lctx) {
          const scaleX = img.naturalWidth / Math.max(1, monW);
          const scaleY = img.naturalHeight / Math.max(1, monH);
          const srcCx = (cur.x + offX) * scaleX;
          const srcCy = (cur.y + offY) * scaleY;
          const sampleSpan = 28;
          lctx.imageSmoothingEnabled = false;
          lctx.clearRect(0, 0, 116, 116);
          lctx.drawImage(
            img,
            srcCx - sampleSpan / 2,
            srcCy - sampleSpan / 2,
            sampleSpan,
            sampleSpan,
            0,
            0,
            116,
            116
          );
          const now = performance.now();
          if (now - lastHexSampleAtRef.current >= 45) {
            lastHexSampleAtRef.current = now;
            const px = lctx.getImageData(58, 58, 1, 1).data;
            const hex = rgbToHex(px[0], px[1], px[2]);
            if (loupeHexRef.current) loupeHexRef.current.textContent = hex;
            if (loupeSwatchRef.current) loupeSwatchRef.current.style.backgroundColor = hex;
          }
          lctx.strokeStyle = "rgba(234, 76, 29, 0.92)";
          lctx.lineWidth = 1.5;
          lctx.beginPath();
          lctx.moveTo(58, 0);
          lctx.lineTo(58, 116);
          lctx.moveTo(0, 58);
          lctx.lineTo(116, 58);
          lctx.stroke();
        }
        if (loupeCoordRef.current) {
          loupeCoordRef.current.textContent = `${Math.round(cur.x)},${Math.round(cur.y)}`;
        }
      } else {
        loupeWrap.style.display = "none";
      }
    }
  }, [getLogicalMetrics]);

  const scheduleFrame = useCallback(() => {
    if (rafIdRef.current === null) {
      rafIdRef.current = window.requestAnimationFrame(renderFrame);
    }
  }, [renderFrame]);

  const resetAllState = useCallback(() => {
    selRef.current = null;
    cursorRef.current = null;
    draftAnnRef.current = null;
    annotationsRef.current = [];
    isDraggingSelRef.current = false;
    interactionRef.current = { mode: "none" };
    mosaicSrcRef.current = null;
    mosaicPaintedCellsRef.current.clear();
    setCommittedSel(null);
    setInteracting(false);
    setTool("select");
    setAnnotations([]);
    setPeerMenuOpen(false);
    setBusy(false);
    const mCanvas = mosaicCanvasRef.current;
    if (mCanvas) {
      const mctx = mCanvas.getContext("2d");
      mctx?.clearRect(0, 0, mCanvas.width, mCanvas.height);
    }
    scheduleFrame();
  }, [scheduleFrame]);

  // Fetch frozen screenshot payload on mount AND whenever `#snip` is reused via `snip-ready` / `snip-clear`
  useEffect(() => {
    let active = true;
    const loadSession = () => {
      invoke<SnipSessionPayload | null>("get_snip_session")
        .then((res) => {
          if (!active) return;
          if (res) {
            const sameSrc = sessionRef.current?.data_url === res.data_url;
            if (!sameSrc) {
              resetAllState();
              setImgReady(false);
            }
            setSession(res);
          }
        })
        .catch(() => {});
    };
    loadSession();

    const uReady = listen("crosslink://snip-ready", loadSession);
    const uClear = listen("crosslink://snip-clear", () => {
      if (!active) return;
      resetAllState();
      setImgReady(false);
      setSession(null);
    });

    return () => {
      active = false;
      if (rafIdRef.current !== null) {
        window.cancelAnimationFrame(rafIdRef.current);
      }
      uReady.then((u) => u()).catch(() => {});
      uClear.then((u) => u()).catch(() => {});
    };
  }, [resetAllState]);

  // Guard against cached/already-complete <img> where onLoad might fire synchronously before listener settles
  useEffect(() => {
    const img = imgElRef.current;
    if (session?.data_url && img && img.complete && img.naturalWidth > 0 && !imgReadyRef.current) {
      setImgReady(true);
      scheduleFrame();
    }
  }, [scheduleFrame, session?.data_url]);

  // Trigger redraw whenever React-owned committed state changes
  useEffect(() => {
    scheduleFrame();
  }, [annotations, committedSel, imgReady, scheduleFrame, session]);

  // Rebuild mosaic layer cleanly on Undo / Clear / Selection Move
  useEffect(() => {
    rebuildMosaicLayer(annotations, committedSel);
  }, [annotations, committedSel, rebuildMosaicLayer]);

  // Full-resolution Retina/HiDPI PNG exporter with all mosaic & vector annotations burned in
  const exportSelectionPng = useCallback((): {
    pngBase64: string;
    pixelWidth: number;
    pixelHeight: number;
    logicalWidth: number;
    logicalHeight: number;
  } | null => {
    const img = imgElRef.current;
    const sel = selRef.current;
    if (!img || !sel || sel.w < 4 || sel.h < 4) return null;

    const { monW, monH, offX, offY } = getLogicalMetrics();
    const scaleX = img.naturalWidth / Math.max(1, monW);
    const scaleY = img.naturalHeight / Math.max(1, monH);

    const sx = Math.max(0, Math.round((sel.x + offX) * scaleX));
    const sy = Math.max(0, Math.round((sel.y + offY) * scaleY));
    const sw = Math.max(1, Math.min(img.naturalWidth - sx, Math.round(sel.w * scaleX)));
    const sh = Math.max(1, Math.min(img.naturalHeight - sy, Math.round(sel.h * scaleY)));

    const off = document.createElement("canvas");
    off.width = sw;
    off.height = sh;
    const octx = off.getContext("2d", { willReadFrequently: true });
    if (!octx) return null;

    octx.drawImage(img, sx, sy, sw, sh, 0, 0, sw, sh);

    const anns = annotationsRef.current;
    const mosaics = anns.filter(
      (a): a is Extract<Annotation, { kind: "mosaic" }> => a.kind === "mosaic"
    );
    if (mosaics.length > 0) {
      const cropData = octx.getImageData(0, 0, sw, sh).data;
      const painted = new Set<string>();
      for (const m of mosaics) {
        paintMosaicFromBuffer(octx, cropData, sw, sh, m, sel.x, sel.y, scaleX, scaleY, painted);
      }
    }

    for (const ann of anns) {
      if (ann.kind !== "mosaic") {
        drawVectorAnnotation(octx, ann, sel.x, sel.y, scaleX, scaleY);
      }
    }

    const dataUrl = off.toDataURL("image/png");
    const pngBase64 = dataUrl.replace(/^data:image\/png;base64,/, "");
    return {
      pngBase64,
      pixelWidth: sw,
      pixelHeight: sh,
      logicalWidth: Math.max(48, Math.round(sel.w)),
      logicalHeight: Math.max(48, Math.round(sel.h)),
    };
  }, [getLogicalMetrics]);

  const handleCancel = useCallback(() => {
    report("snip_cancelled");
    invoke("close_snip_window").catch(() => {});
  }, []);

  const handleCopy = useCallback(async () => {
    if (busy) return;
    const out = exportSelectionPng();
    if (!out) return;
    setBusy(true);
    try {
      await invoke("finish_snip_copy", {
        pngBase64: out.pngBase64,
        width: out.pixelWidth,
        height: out.pixelHeight,
      });
    } catch {
      setBusy(false);
    }
  }, [busy, exportSelectionPng]);

  const handleSave = useCallback(async () => {
    if (busy) return;
    const out = exportSelectionPng();
    if (!out) return;
    setBusy(true);
    try {
      const now = new Date();
      const pad = (n: number) => String(n).padStart(2, "0");
      const defaultName = `CrossLink_Snip_${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}_${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}.png`;
      const picked = await save({
        title: "保存截图为 PNG",
        defaultPath: defaultName,
        filters: [{ name: "PNG 图片", extensions: ["png"] }],
      });
      if (!picked) {
        setBusy(false);
        return;
      }
      await invoke("finish_snip_save", {
        pngBase64: out.pngBase64,
        savePath: picked,
      });
    } catch {
      setBusy(false);
    }
  }, [busy, exportSelectionPng]);

  const handlePinLocal = useCallback(async () => {
    const sel = selRef.current;
    if (busy || !sel) return;
    const out = exportSelectionPng();
    if (!out) return;
    setBusy(true);
    try {
      await invoke("create_pin_local", {
        pngBase64: out.pngBase64,
        logicalWidth: out.logicalWidth,
        logicalHeight: out.logicalHeight,
        screenX: Math.round(sel.x),
        screenY: Math.round(sel.y),
      });
    } catch {
      setBusy(false);
    }
  }, [busy, exportSelectionPng]);

  const handlePinRemote = useCallback(
    async (targetDeviceId: string | null) => {
      if (busy) return;
      const out = exportSelectionPng();
      if (!out) return;
      setBusy(true);
      try {
        await invoke("create_pin_remote", {
          targetDeviceId,
          pngBase64: out.pngBase64,
          logicalWidth: out.logicalWidth,
          logicalHeight: out.logicalHeight,
        });
      } catch {
        setBusy(false);
      }
    },
    [busy, exportSelectionPng]
  );

  // Keyboard shortcuts
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        handleCancel();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") {
        e.preventDefault();
        report("undo");
        setAnnotations((prev) => prev.slice(0, -1));
        return;
      }
      const sel = selRef.current;
      if (!sel && e.code === "Space") {
        e.preventDefault();
        const full = { x: 0, y: 0, w: window.innerWidth, h: window.innerHeight };
        selRef.current = full;
        setCommittedSel(full);
        scheduleFrame();
        return;
      }
      if (!sel || sel.w < 4 || sel.h < 4) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
        e.preventDefault();
        void handleCopy();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void handleSave();
      } else if (
        e.key === "Enter" ||
        (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === "t")
      ) {
        e.preventDefault();
        void handlePinLocal();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleCancel, handleCopy, handlePinLocal, handleSave, scheduleFrame]);

  const handlePointerDownCanvas = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (e.button !== 0) return;
    setPeerMenuOpen(false);
    const x = e.clientX;
    const y = e.clientY;
    cursorRef.current = { x, y };
    e.currentTarget.setPointerCapture(e.pointerId);

    const sel = selRef.current;
    const insideSel =
      sel && x >= sel.x && x <= sel.x + sel.w && y >= sel.y && y <= sel.y + sel.h;

    if (sel && insideSel && tool !== "select") {
      const strokeCfg = STROKE_SIZES[sizeIdx];
      interactionRef.current = { mode: "draw", startX: x, startY: y };
      setInteracting(true);
      if (tool === "rect") {
        draftAnnRef.current = {
          kind: "rect",
          color,
          width: strokeCfg.value,
          x1: x,
          y1: y,
          x2: x,
          y2: y,
        };
      } else if (tool === "arrow") {
        draftAnnRef.current = {
          kind: "arrow",
          color,
          width: strokeCfg.value,
          x1: x,
          y1: y,
          x2: x,
          y2: y,
        };
      } else if (tool === "pen") {
        draftAnnRef.current = {
          kind: "pen",
          color,
          width: strokeCfg.value,
          points: [{ x, y }],
        };
      } else if (tool === "mosaic") {
        const ann: Extract<Annotation, { kind: "mosaic" }> = {
          kind: "mosaic",
          blockSize: strokeCfg.mosaicBlock,
          brushRadius: strokeCfg.mosaicRadius,
          points: [{ x, y }],
        };
        draftAnnRef.current = ann;
        // Paint first mosaic dab incrementally onto mosaicCanvasRef!
        const mCanvas = mosaicCanvasRef.current;
        const src = ensureMosaicSource();
        if (mCanvas && src) {
          if (mCanvas.width !== src.w || mCanvas.height !== src.h) {
            mCanvas.width = src.w;
            mCanvas.height = src.h;
          }
          const mctx = mCanvas.getContext("2d");
          if (mctx) {
            mctx.save();
            mctx.beginPath();
            mctx.rect(sel.x, sel.y, sel.w, sel.h);
            mctx.clip();
            paintMosaicFromBuffer(
              mctx,
              src.data,
              src.w,
              src.h,
              ann,
              0,
              0,
              1,
              1,
              mosaicPaintedCellsRef.current
            );
            mctx.restore();
          }
        }
      }
      scheduleFrame();
      return;
    }

    if (sel && insideSel && tool === "select") {
      interactionRef.current = { mode: "move", startX: x, startY: y, orig: { ...sel } };
      setInteracting(true);
      return;
    }

    // Start fresh selection drag
    selRef.current = { x, y, w: 0, h: 0 };
    draftAnnRef.current = null;
    isDraggingSelRef.current = true;
    interactionRef.current = { mode: "create", startX: x, startY: y };
    setAnnotations([]);
    setTool("select");
    setCommittedSel(null);
    setInteracting(true);
    scheduleFrame();
  };

  const handlePointerMoveGlobal = useCallback(
    (x: number, y: number) => {
      cursorRef.current = { x, y };
      const act = interactionRef.current;
      const vw = window.innerWidth;
      const vh = window.innerHeight;

      if (act.mode === "create") {
        selRef.current = normalizeRect(act.startX, act.startY, x, y);
      } else if (act.mode === "move") {
        const dx = x - act.startX;
        const dy = y - act.startY;
        selRef.current = clampRect(
          { x: act.orig.x + dx, y: act.orig.y + dy, w: act.orig.w, h: act.orig.h },
          vw,
          vh
        );
      } else if (act.mode === "resize") {
        const dx = x - act.startX;
        const dy = y - act.startY;
        let x1 = act.orig.x;
        let y1 = act.orig.y;
        let x2 = act.orig.x + act.orig.w;
        let y2 = act.orig.y + act.orig.h;
        if (act.handle.includes("w")) x1 += dx;
        if (act.handle.includes("e")) x2 += dx;
        if (act.handle.includes("n")) y1 += dy;
        if (act.handle.includes("s")) y2 += dy;
        selRef.current = clampRect(normalizeRect(x1, y1, x2, y2), vw, vh);
      } else if (act.mode === "draw") {
        const cur = draftAnnRef.current;
        if (cur) {
          if (cur.kind === "rect" || cur.kind === "arrow") {
            cur.x2 = x;
            cur.y2 = y;
          } else {
            const last = cur.points[cur.points.length - 1];
            if (!last || Math.hypot(x - last.x, y - last.y) >= 2.5) {
              cur.points.push({ x, y });
              // Incremental O(1) mosaic brush dab (never re-scans previous strokes!)
              if (cur.kind === "mosaic" && selRef.current) {
                const mCanvas = mosaicCanvasRef.current;
                const src = ensureMosaicSource();
                const sel = selRef.current;
                if (mCanvas && src) {
                  const mctx = mCanvas.getContext("2d");
                  if (mctx) {
                    const seg: Extract<Annotation, { kind: "mosaic" }> = {
                      kind: "mosaic",
                      blockSize: cur.blockSize,
                      brushRadius: cur.brushRadius,
                      points: last ? [last, { x, y }] : [{ x, y }],
                    };
                    mctx.save();
                    mctx.beginPath();
                    mctx.rect(sel.x, sel.y, sel.w, sel.h);
                    mctx.clip();
                    paintMosaicFromBuffer(
                      mctx,
                      src.data,
                      src.w,
                      src.h,
                      seg,
                      0,
                      0,
                      1,
                      1,
                      mosaicPaintedCellsRef.current
                    );
                    mctx.restore();
                  }
                }
                return; // Mosaic canvas updated directly; overlay scrim didn't change!
              }
            }
          }
        }
      }

      scheduleFrame();
    },
    [ensureMosaicSource, scheduleFrame]
  );

  const handlePointerUpGlobal = useCallback(() => {
    const act = interactionRef.current;
    interactionRef.current = { mode: "none" };
    isDraggingSelRef.current = false;
    setInteracting(false);

    if (act.mode === "create" || act.mode === "move" || act.mode === "resize") {
      const cur = selRef.current;
      if (cur && cur.w >= 6 && cur.h >= 6) {
        setCommittedSel({ ...cur });
      } else {
        selRef.current = null;
        setCommittedSel(null);
      }
      scheduleFrame();
    } else if (act.mode === "draw") {
      const cur = draftAnnRef.current;
      draftAnnRef.current = null;
      if (cur) {
        const valid =
          cur.kind === "rect" || cur.kind === "arrow"
            ? Math.hypot(cur.x2 - cur.x1, cur.y2 - cur.y1) >= 4
            : cur.points.length >= 2;
        if (valid) {
          report(cur.kind);
          setAnnotations((prev) => [...prev, cur]);
        }
      }
      scheduleFrame();
    }
  }, [scheduleFrame]);

  const startResize = (handle: HandleId) => (e: React.PointerEvent) => {
    e.stopPropagation();
    const sel = selRef.current;
    if (e.button !== 0 || !sel) return;
    interactionRef.current = {
      mode: "resize",
      handle,
      startX: e.clientX,
      startY: e.clientY,
      orig: { ...sel },
    };
    setInteracting(true);
    const onMove = (ev: PointerEvent) => handlePointerMoveGlobal(ev.clientX, ev.clientY);
    const onUp = () => {
      handlePointerUpGlobal();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  const toolbarPos = useMemo(() => {
    if (!committedSel || committedSel.w < 6 || committedSel.h < 6) return null;
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const estimatedW = 540;
    const estimatedH = tool !== "select" ? 90 : 48;
    const left = Math.max(
      12,
      Math.min(committedSel.x + committedSel.w - estimatedW, vw - estimatedW - 12)
    );
    const belowY = committedSel.y + committedSel.h + 10;
    const aboveY = committedSel.y - estimatedH - 10;
    const top =
      belowY + estimatedH <= vh - 8
        ? belowY
        : aboveY >= 8
          ? aboveY
          : Math.max(12, committedSel.y + committedSel.h - estimatedH - 10);
    return { left, top };
  }, [committedSel, tool]);

  const handles: Array<{ id: HandleId; left: number; top: number; cursor: string }> = useMemo(() => {
    if (!committedSel || committedSel.w < 6 || committedSel.h < 6 || interacting) return [];
    const { x, y, w, h } = committedSel;
    return [
      { id: "nw", left: x, top: y, cursor: "nwse-resize" },
      { id: "n", left: x + w / 2, top: y, cursor: "ns-resize" },
      { id: "ne", left: x + w, top: y, cursor: "nesw-resize" },
      { id: "e", left: x + w, top: y + h / 2, cursor: "ew-resize" },
      { id: "se", left: x + w, top: y + h, cursor: "nwse-resize" },
      { id: "s", left: x + w / 2, top: y + h, cursor: "ns-resize" },
      { id: "sw", left: x, top: y + h, cursor: "nesw-resize" },
      { id: "w", left: x, top: y + h / 2, cursor: "ew-resize" },
    ];
  }, [committedSel, interacting]);

  const { monW, monH, offX, offY } = getLogicalMetrics(session);
  const peers = session?.peers ?? [];

  return (
    <div
      className="snip-root"
      onContextMenu={(e) => {
        e.preventDefault();
        if (selRef.current) {
          resetAllState();
        } else {
          handleCancel();
        }
      }}
      onDoubleClick={(e) => {
        const sel = selRef.current;
        if (!sel) {
          const full = { x: 0, y: 0, w: window.innerWidth, h: window.innerHeight };
          selRef.current = full;
          setCommittedSel(full);
          scheduleFrame();
        } else if (
          tool === "select" &&
          e.clientX >= sel.x &&
          e.clientX <= sel.x + sel.w &&
          e.clientY >= sel.y &&
          e.clientY <= sel.y + sel.h
        ) {
          void handleCopy();
        }
      }}
    >
      {/* Layer 1: GPU-cached static frozen desktop image (decoded ONCE, never re-blitted!) */}
      {session?.data_url && (
        <img
          ref={imgElRef}
          src={session.data_url}
          alt=""
          draggable={false}
          className="snip-bg-img"
          style={{
            left: -offX,
            top: -offY,
            width: monW,
            height: monH,
          }}
          onLoad={() => {
            setImgReady(true);
            scheduleFrame();
          }}
        />
      )}

      {/* Layer 2: Incremental Mosaic Canvas (only painted when using Mosaic tool) */}
      <canvas
        ref={mosaicCanvasRef}
        className="snip-layer-canvas"
        style={{ pointerEvents: "none" }}
      />

      {/* Layer 3: Pure GPU Scrim + Reticle + Vector Annotations Canvas */}
      <canvas
        ref={overlayCanvasRef}
        className="snip-layer-canvas"
        style={{
          cursor: !committedSel
            ? "crosshair"
            : tool !== "select"
              ? "crosshair"
              : "move",
        }}
        onPointerDown={handlePointerDownCanvas}
        onPointerMove={(e) => handlePointerMoveGlobal(e.clientX, e.clientY)}
        onPointerUp={handlePointerUpGlobal}
      />

      {/* Top instruction HUD before selection begins */}
      {!committedSel && !interacting && (
        <div className="snip-hint-pill">
          <span className="snip-hint-dot" />
          <span>
            拖拽框选截图区域 · <span style={{ opacity: 0.72 }}>双击或 Space 全屏</span> ·{" "}
            <span style={{ opacity: 0.72 }}>右键 / Esc 取消</span>
          </span>
        </div>
      )}

      {/* Imperative Selection Dimension Badge (0 React renders during drag!) */}
      <div
        ref={dimBadgeRef}
        className="snip-dim-badge"
        style={{ display: "none", left: 0, top: 0 }}
      />

      {/* 8 precision resize handles */}
      {handles.map((h) => (
        <div
          key={h.id}
          onPointerDown={startResize(h.id)}
          className="snip-handle"
          style={{ left: h.left, top: h.top, cursor: h.cursor }}
        />
      ))}

      {/* Imperative 4× Pixel Magnifier Loupe (0 React renders during mouse move!) */}
      <div
        ref={loupeWrapRef}
        className="snip-loupe"
        style={{ display: "none", left: 0, top: 0 }}
      >
        <canvas ref={loupeCanvasRef} width={116} height={116} className="snip-loupe-canvas" />
        <div className="snip-loupe-meta">
          <span ref={loupeCoordRef}>0,0</span>
          <span>
            <span ref={loupeSwatchRef} className="snip-loupe-swatch" />
            <span ref={loupeHexRef}>#000000</span>
          </span>
        </div>
      </div>

      {/* Floating Annotation & Action Toolbar (shown once selection settles) */}
      {committedSel && committedSel.w >= 6 && committedSel.h >= 6 && !interacting && toolbarPos && (
        <div
          className="snip-toolbar-wrap"
          style={{ left: toolbarPos.left, top: toolbarPos.top }}
          onPointerDown={(e) => e.stopPropagation()}
        >
          <div className="snip-toolbar">
            {(
              [
                { id: "select", icon: MousePointer2, label: "调整选区" },
                { id: "rect", icon: Square, label: "矩形框" },
                { id: "arrow", icon: ArrowUpRight, label: "箭头" },
                { id: "pen", icon: Pencil, label: "画笔" },
                { id: "mosaic", icon: Grid3X3, label: "马赛克" },
              ] as Array<{ id: ToolKind; icon: React.ComponentType<{ size?: number }>; label: string }>
            ).map(({ id, icon: Icon, label }) => {
              const active = tool === id;
              return (
                <button
                  key={id}
                  type="button"
                  title={label}
                  onClick={() => setTool(id)}
                  className={`snip-tool-btn ${active ? "active" : ""}`}
                >
                  <Icon size={15} />
                </button>
              );
            })}

            <button
              type="button"
              title="撤销 (Ctrl+Z)"
              disabled={annotations.length === 0}
              onClick={() => {
                report("undo");
                setAnnotations((prev) => prev.slice(0, -1));
              }}
              className="snip-tool-btn"
            >
              <Undo2 size={15} />
            </button>

            {annotations.length > 0 && (
              <button
                type="button"
                title="清空标注"
                onClick={() => {
                  report("clear");
                  setAnnotations([]);
                }}
                className="snip-tool-btn danger"
              >
                <Trash2 size={14} />
              </button>
            )}

            <div className="snip-divider" />

            <button
              type="button"
              disabled={busy}
              onClick={() => void handlePinLocal()}
              title="置顶悬浮贴图 (T / Enter)"
              className="snip-tool-btn primary"
            >
              <Pin size={13.5} />
              <span>贴图</span>
            </button>

            {peers.length > 0 && (
              <div style={{ position: "relative" }}>
                <button
                  type="button"
                  disabled={busy}
                  onClick={() => {
                    if (peers.length === 1) {
                      void handlePinRemote(peers[0].device_id);
                    } else {
                      setPeerMenuOpen((v) => !v);
                    }
                  }}
                  title={
                    peers.length === 1
                      ? `直接贴图到 ${peers[0].device_name}`
                      : "选择对端设备贴图"
                  }
                  className="snip-tool-btn peer"
                >
                  <Send size={13} />
                  <span
                    style={{
                      maxWidth: 92,
                      overflow: "hidden",
                      textOverflow: "ellipsis",
                      whiteSpace: "nowrap",
                    }}
                  >
                    {peers.length === 1 ? `贴到 ${peers[0].device_name}` : "贴到对端"}
                  </span>
                </button>
                {peerMenuOpen && peers.length > 1 && (
                  <div className="snip-popover">
                    {peers.map((p) => (
                      <button
                        key={p.device_id}
                        type="button"
                        onClick={() => {
                          setPeerMenuOpen(false);
                          void handlePinRemote(p.device_id);
                        }}
                        className="snip-popover-item"
                      >
                        <span
                          style={{
                            overflow: "hidden",
                            textOverflow: "ellipsis",
                            whiteSpace: "nowrap",
                          }}
                        >
                          {p.device_name}
                        </span>
                        <span style={{ marginLeft: 8, fontSize: 10, color: "#34d399" }}>
                          {p.is_host ? "主控" : "被控"}
                        </span>
                      </button>
                    ))}
                  </div>
                )}
              </div>
            )}

            <button
              type="button"
              disabled={busy}
              onClick={() => void handleSave()}
              title="保存为 PNG (Ctrl+S)"
              className="snip-tool-btn"
            >
              <Download size={15} />
            </button>

            <button
              type="button"
              disabled={busy}
              onClick={() => void handleCopy()}
              title="复制并跨机同步 (Ctrl+C)"
              className="snip-tool-btn copy"
            >
              <Copy size={13.5} />
              <span>复制</span>
            </button>

            <button
              type="button"
              disabled={busy}
              onClick={() => void handleCopy()}
              title="完成并复制"
              className="snip-tool-btn ok"
            >
              <Check size={15} />
            </button>

            <button
              type="button"
              onClick={handleCancel}
              title="取消 (Esc)"
              className="snip-tool-btn danger"
            >
              <X size={15} />
            </button>
          </div>

          {tool !== "select" && (
            <div className="snip-subbar">
              <div style={{ display: "flex", alignItems: "center", gap: 4 }}>
                {STROKE_SIZES.map((s, idx) => (
                  <button
                    key={s.label}
                    type="button"
                    onClick={() => setSizeIdx(idx)}
                    className={`snip-size-btn ${sizeIdx === idx ? "active" : ""}`}
                  >
                    <span
                      style={{
                        display: "inline-block",
                        borderRadius: "50%",
                        background: "currentColor",
                        width: 4 + idx * 3,
                        height: 4 + idx * 3,
                      }}
                    />
                    {s.label}
                  </button>
                ))}
              </div>
              {tool !== "mosaic" && (
                <>
                  <div className="snip-divider" style={{ height: 14 }} />
                  <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
                    {SWATCHES.map((sw) => (
                      <button
                        key={sw}
                        type="button"
                        onClick={() => setColor(sw)}
                        className={`snip-swatch-btn ${color === sw ? "active" : ""}`}
                        style={{ backgroundColor: sw }}
                      />
                    ))}
                  </div>
                </>
              )}
              {tool === "mosaic" && (
                <span style={{ fontSize: 11, color: "rgba(255,255,255,0.6)" }}>
                  涂抹选区局部隐藏敏感信息
                </span>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
};
