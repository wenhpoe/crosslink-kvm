import React, { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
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
  "#FF4F00", // Signal Orange (CrossLink Signature)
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
 * Apply true pixel-block averaged mosaic onto a target canvas context for all mosaic strokes.
 * Operates directly on the underlying rendered screenshot pixels so it works identically for
 * both live preview and full-Retina cropped PNG export.
 */
function applyMosaicAnnotation(
  ctx: CanvasRenderingContext2D,
  ann: Extract<Annotation, { kind: "mosaic" }>,
  canvasW: number,
  canvasH: number,
  offsetX: number,
  offsetY: number,
  scaleX: number,
  scaleY: number
) {
  if (ann.points.length === 0 || canvasW <= 0 || canvasH <= 0) return;
  const block = Math.max(4, Math.round(ann.blockSize * ((scaleX + scaleY) / 2)));
  const radius = Math.max(block, Math.round(ann.brushRadius * ((scaleX + scaleY) / 2)));

  // Collect unique touched grid cells (deduplicated so strokes are fast and crisp!)
  const cells = new Set<string>();
  const addPoint = (px: number, py: number) => {
    const gxMin = Math.max(0, Math.floor((px - radius) / block));
    const gxMax = Math.min(Math.floor((canvasW - 1) / block), Math.floor((px + radius) / block));
    const gyMin = Math.max(0, Math.floor((py - radius) / block));
    const gyMax = Math.min(Math.floor((canvasH - 1) / block), Math.floor((py + radius) / block));
    const r2 = radius * radius;
    for (let gy = gyMin; gy <= gyMax; gy++) {
      const cy = gy * block + block / 2;
      for (let gx = gxMin; gx <= gxMax; gx++) {
        const cx = gx * block + block / 2;
        if ((cx - px) * (cx - px) + (cy - py) * (cy - py) <= r2) {
          cells.add(`${gx},${gy}`);
        }
      }
    }
  };

  for (let i = 0; i < ann.points.length; i++) {
    const p = ann.points[i];
    const cx = (p.x - offsetX) * scaleX;
    const cy = (p.y - offsetY) * scaleY;
    addPoint(cx, cy);
    if (i > 0) {
      const prev = ann.points[i - 1];
      const px = (prev.x - offsetX) * scaleX;
      const py = (prev.y - offsetY) * scaleY;
      const dist = Math.hypot(cx - px, cy - py);
      const steps = Math.ceil(dist / (block * 0.6));
      for (let s = 1; s < steps; s++) {
        const t = s / steps;
        addPoint(px + (cx - px) * t, py + (cy - py) * t);
      }
    }
  }

  if (cells.size === 0) return;

  // Compute tight bounding box for a single `getImageData` read (100x faster than per-cell reads!)
  let minX = canvasW;
  let minY = canvasH;
  let maxX = 0;
  let maxY = 0;
  const parsed: Array<[number, number]> = [];
  cells.forEach((key) => {
    const [gx, gy] = key.split(",").map(Number);
    parsed.push([gx, gy]);
    const bx = gx * block;
    const by = gy * block;
    minX = Math.min(minX, bx);
    minY = Math.min(minY, by);
    maxX = Math.max(maxX, Math.min(canvasW, bx + block));
    maxY = Math.max(maxY, Math.min(canvasH, by + block));
  });

  const bw = maxX - minX;
  const bh = maxY - minY;
  if (bw <= 0 || bh <= 0) return;

  const imgData = ctx.getImageData(minX, minY, bw, bh);
  const data = imgData.data;

  for (const [gx, gy] of parsed) {
    const x0 = gx * block - minX;
    const y0 = gy * block - minY;
    const x1 = Math.min(bw, x0 + block);
    const y1 = Math.min(bh, y0 + block);
    let sr = 0;
    let sg = 0;
    let sb = 0;
    let count = 0;
    for (let y = y0; y < y1; y++) {
      const row = y * bw * 4;
      for (let x = x0; x < x1; x++) {
        const idx = row + x * 4;
        sr += data[idx];
        sg += data[idx + 1];
        sb += data[idx + 2];
        count++;
      }
    }
    if (count === 0) continue;
    ctx.fillStyle = `rgb(${Math.round(sr / count)}, ${Math.round(sg / count)}, ${Math.round(sb / count)})`;
    ctx.fillRect(gx * block, gy * block, x1 - x0, y1 - y0);
  }
}

export const SnipWindow: React.FC = () => {
  const [session, setSession] = useState<SnipSessionPayload | null>(null);
  const [imgReady, setImgReady] = useState(false);
  const [sel, setSel] = useState<Rect | null>(null);
  const [tool, setTool] = useState<ToolKind>("select");
  const [color, setColor] = useState<string>(SWATCHES[0]);
  const [sizeIdx, setSizeIdx] = useState<number>(1);
  const [annotations, setAnnotations] = useState<Annotation[]>([]);
  const [draftAnn, setDraftAnn] = useState<Annotation | null>(null);
  const [cursor, setCursor] = useState<{ x: number; y: number } | null>(null);
  const [isDraggingSel, setIsDraggingSel] = useState(false);
  const [peerMenuOpen, setPeerMenuOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [pixelHex, setPixelHex] = useState<string>("#000000");

  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const loupeRef = useRef<HTMLCanvasElement | null>(null);
  const imgRef = useRef<HTMLImageElement | null>(null);

  const interactionRef = useRef<
    | { mode: "none" }
    | { mode: "create"; startX: number; startY: number }
    | { mode: "move"; startX: number; startY: number; orig: Rect }
    | { mode: "resize"; handle: HandleId; startX: number; startY: number; orig: Rect }
    | { mode: "draw"; startX: number; startY: number }
  >({ mode: "none" });

  // Fetch initial frozen screenshot payload + listen for macOS Notch offset refinement
  useEffect(() => {
    let active = true;
    const load = () => {
      invoke<SnipSessionPayload | null>("get_snip_session")
        .then((res) => {
          if (active && res) {
            setSession(res);
          }
        })
        .catch(() => {});
    };
    load();
    const unlistenPromise = listen("crosslink://snip-ready", load);
    return () => {
      active = false;
      unlistenPromise.then((u) => u()).catch(() => {});
    };
  }, []);

  // Decode frozen screenshot image once
  useEffect(() => {
    if (!session?.data_url) return;
    const img = new Image();
    img.onload = () => {
      imgRef.current = img;
      setImgReady(true);
    };
    img.src = session.data_url;
  }, [session?.data_url]);

  const getLogicalMetrics = useCallback(() => {
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const monW = session?.is_macos ? session.monitor_width || vw : vw;
    const monH = session?.is_macos ? session.monitor_height || vh : vh;
    const offX = session?.view_offset_x ?? 0;
    const offY = session?.view_offset_y ?? 0;
    return { vw, vh, monW, monH, offX, offY };
  }, [session]);

  // Render frozen screenshot + scrim + selection border + annotations
  const redraw = useCallback(() => {
    const canvas = canvasRef.current;
    const img = imgRef.current;
    if (!canvas || !img || !imgReady) return;

    const dpr = window.devicePixelRatio || 1;
    const { vw, vh, monW, monH, offX, offY } = getLogicalMetrics();
    const targetW = Math.round(vw * dpr);
    const targetH = Math.round(vh * dpr);
    if (canvas.width !== targetW || canvas.height !== targetH) {
      canvas.width = targetW;
      canvas.height = targetH;
    }

    const ctx = canvas.getContext("2d", { willReadFrequently: true });
    if (!ctx) return;

    ctx.save();
    ctx.setTransform(1, 0, 0, 1, 0, 0);
    ctx.clearRect(0, 0, targetW, targetH);

    // Draw crisp full-res frozen desktop aligned pixel-for-pixel with OS desktop underneath
    ctx.drawImage(img, -offX * dpr, -offY * dpr, monW * dpr, monH * dpr);

    // Draw annotations clipped strictly to the selection region
    const allAnns = draftAnn ? [...annotations, draftAnn] : annotations;
    if (sel && sel.w >= 4 && sel.h >= 4 && allAnns.length > 0) {
      ctx.save();
      ctx.beginPath();
      ctx.rect(sel.x * dpr, sel.y * dpr, sel.w * dpr, sel.h * dpr);
      ctx.clip();
      for (const ann of allAnns) {
        if (ann.kind === "mosaic") {
          applyMosaicAnnotation(ctx, ann, targetW, targetH, 0, 0, dpr, dpr);
        } else {
          drawVectorAnnotation(ctx, ann, 0, 0, dpr, dpr);
        }
      }
      ctx.restore();
    }

    // Dark translucent scrim outside selection
    ctx.fillStyle = "rgba(8, 10, 14, 0.48)";
    if (sel && sel.w >= 4 && sel.h >= 4) {
      const sx = sel.x * dpr;
      const sy = sel.y * dpr;
      const sw = sel.w * dpr;
      const sh = sel.h * dpr;
      ctx.fillRect(0, 0, targetW, sy);
      ctx.fillRect(0, sy + sh, targetW, Math.max(0, targetH - (sy + sh)));
      ctx.fillRect(0, sy, sx, sh);
      ctx.fillRect(sx + sw, sy, Math.max(0, targetW - (sx + sw)), sh);

      // Signal Orange selection reticle
      ctx.strokeStyle = "#FF4F00";
      ctx.lineWidth = Math.max(1.5, 1.5 * dpr);
      ctx.strokeRect(sx + 0.5, sy + 0.5, Math.max(1, sw - 1), Math.max(1, sh - 1));
    } else {
      ctx.fillRect(0, 0, targetW, targetH);
      // Subtle precision crosshair before selection begins
      if (cursor) {
        ctx.strokeStyle = "rgba(255, 79, 0, 0.55)";
        ctx.lineWidth = Math.max(1, dpr);
        ctx.setLineDash([4 * dpr, 4 * dpr]);
        ctx.beginPath();
        ctx.moveTo(cursor.x * dpr, 0);
        ctx.lineTo(cursor.x * dpr, targetH);
        ctx.moveTo(0, cursor.y * dpr);
        ctx.lineTo(targetW, cursor.y * dpr);
        ctx.stroke();
        ctx.setLineDash([]);
      }
    }

    ctx.restore();
  }, [annotations, cursor, draftAnn, getLogicalMetrics, imgReady, sel]);

  useEffect(() => {
    redraw();
  }, [redraw]);

  // Update 4× Pixel Magnifier Loupe when selecting
  useEffect(() => {
    const showLoupe = Boolean(cursor && imgReady && (!sel || isDraggingSel));
    if (!showLoupe || !cursor || !loupeRef.current || !imgRef.current) return;

    const loupe = loupeRef.current;
    const lctx = loupe.getContext("2d", { willReadFrequently: true });
    const img = imgRef.current;
    if (!lctx) return;

    const { monW, monH, offX, offY } = getLogicalMetrics();
    const scaleX = img.naturalWidth / Math.max(1, monW);
    const scaleY = img.naturalHeight / Math.max(1, monH);
    const srcCx = (cursor.x + offX) * scaleX;
    const srcCy = (cursor.y + offY) * scaleY;

    const sampleSpan = 28; // 28x28 native pixels magnified to 112x112 (4x zoom)
    lctx.imageSmoothingEnabled = false;
    lctx.clearRect(0, 0, loupe.width, loupe.height);
    lctx.drawImage(
      img,
      srcCx - sampleSpan / 2,
      srcCy - sampleSpan / 2,
      sampleSpan,
      sampleSpan,
      0,
      0,
      loupe.width,
      loupe.height
    );

    const centerPx = lctx.getImageData(loupe.width / 2, loupe.height / 2, 1, 1).data;
    setPixelHex(rgbToHex(centerPx[0], centerPx[1], centerPx[2]));

    // Crosshair inside magnifier
    lctx.strokeStyle = "rgba(255, 79, 0, 0.9)";
    lctx.lineWidth = 1.5;
    lctx.beginPath();
    lctx.moveTo(loupe.width / 2, 0);
    lctx.lineTo(loupe.width / 2, loupe.height);
    lctx.moveTo(0, loupe.height / 2);
    lctx.lineTo(loupe.width, loupe.height / 2);
    lctx.stroke();
  }, [cursor, getLogicalMetrics, imgReady, isDraggingSel, sel]);

  // Full-resolution Retina/HiDPI PNG exporter with all mosaic & vector annotations burned in
  const exportSelectionPng = useCallback((): {
    pngBase64: string;
    pixelWidth: number;
    pixelHeight: number;
    logicalWidth: number;
    logicalHeight: number;
  } | null => {
    const img = imgRef.current;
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

    for (const ann of annotations) {
      if (ann.kind === "mosaic") {
        applyMosaicAnnotation(octx, ann, sw, sh, sel.x, sel.y, scaleX, scaleY);
      } else {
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
  }, [annotations, getLogicalMetrics, sel]);

  const handleCancel = useCallback(() => {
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
  }, [busy, exportSelectionPng, sel]);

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

  // Keyboard shortcuts inside Snip overlay
  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        handleCancel();
        return;
      }
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "z") {
        e.preventDefault();
        setAnnotations((prev) => prev.slice(0, -1));
        return;
      }
      if (!sel && e.code === "Space") {
        e.preventDefault();
        setSel({ x: 0, y: 0, w: window.innerWidth, h: window.innerHeight });
        return;
      }
      if (!sel || sel.w < 4 || sel.h < 4) return;
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "c") {
        e.preventDefault();
        void handleCopy();
      } else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void handleSave();
      } else if (e.key === "Enter" || (!e.ctrlKey && !e.metaKey && !e.altKey && e.key.toLowerCase() === "t")) {
        e.preventDefault();
        void handlePinLocal();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [handleCancel, handleCopy, handlePinLocal, handleSave, sel]);

  const handlePointerDownCanvas = (e: React.PointerEvent<HTMLCanvasElement>) => {
    if (e.button === 2) return;
    if (e.button !== 0) return;
    setPeerMenuOpen(false);
    const x = e.clientX;
    const y = e.clientY;
    setCursor({ x, y });
    e.currentTarget.setPointerCapture(e.pointerId);

    const insideSel =
      sel && x >= sel.x && x <= sel.x + sel.w && y >= sel.y && y <= sel.y + sel.h;

    if (sel && insideSel && tool !== "select") {
      // Begin drawing basic annotation inside selection
      const strokeCfg = STROKE_SIZES[sizeIdx];
      interactionRef.current = { mode: "draw", startX: x, startY: y };
      if (tool === "rect") {
        setDraftAnn({ kind: "rect", color, width: strokeCfg.value, x1: x, y1: y, x2: x, y2: y });
      } else if (tool === "arrow") {
        setDraftAnn({ kind: "arrow", color, width: strokeCfg.value, x1: x, y1: y, x2: x, y2: y });
      } else if (tool === "pen") {
        setDraftAnn({ kind: "pen", color, width: strokeCfg.value, points: [{ x, y }] });
      } else if (tool === "mosaic") {
        setDraftAnn({
          kind: "mosaic",
          blockSize: strokeCfg.mosaicBlock,
          brushRadius: strokeCfg.mosaicRadius,
          points: [{ x, y }],
        });
      }
      return;
    }

    if (sel && insideSel && tool === "select") {
      interactionRef.current = { mode: "move", startX: x, startY: y, orig: { ...sel } };
      return;
    }

    // Start brand-new selection rectangle
    setAnnotations([]);
    setDraftAnn(null);
    setTool("select");
    setIsDraggingSel(true);
    interactionRef.current = { mode: "create", startX: x, startY: y };
    setSel({ x, y, w: 0, h: 0 });
  };

  const handlePointerMoveGlobal = useCallback(
    (x: number, y: number) => {
      setCursor({ x, y });
      const act = interactionRef.current;
      if (act.mode === "none") return;

      const vw = window.innerWidth;
      const vh = window.innerHeight;

      if (act.mode === "create") {
        setSel(normalizeRect(act.startX, act.startY, x, y));
      } else if (act.mode === "move") {
        const dx = x - act.startX;
        const dy = y - act.startY;
        setSel(
          clampRect(
            { x: act.orig.x + dx, y: act.orig.y + dy, w: act.orig.w, h: act.orig.h },
            vw,
            vh
          )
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
        setSel(clampRect(normalizeRect(x1, y1, x2, y2), vw, vh));
      } else if (act.mode === "draw") {
        setDraftAnn((prev) => {
          if (!prev) return null;
          if (prev.kind === "rect" || prev.kind === "arrow") {
            return { ...prev, x2: x, y2: y };
          }
          const last = prev.points[prev.points.length - 1];
          if (last && Math.hypot(x - last.x, y - last.y) < 2) return prev;
          return { ...prev, points: [...prev.points, { x, y }] };
        });
      }
    },
    []
  );

  const handlePointerUpGlobal = useCallback(() => {
    const act = interactionRef.current;
    interactionRef.current = { mode: "none" };
    setIsDraggingSel(false);

    if (act.mode === "create") {
      setSel((cur) => (cur && cur.w >= 6 && cur.h >= 6 ? cur : null));
    } else if (act.mode === "draw") {
      setDraftAnn((cur) => {
        if (cur) {
          const valid =
            cur.kind === "rect" || cur.kind === "arrow"
              ? Math.hypot(cur.x2 - cur.x1, cur.y2 - cur.y1) >= 4
              : cur.points.length >= 2;
          if (valid) {
            setAnnotations((prev) => [...prev, cur]);
          }
        }
        return null;
      });
    }
  }, []);

  // Handle dragging resize knobs cleanly via window pointer listeners
  const startResize = (handle: HandleId) => (e: React.PointerEvent) => {
    e.stopPropagation();
    if (e.button !== 0 || !sel) return;
    interactionRef.current = {
      mode: "resize",
      handle,
      startX: e.clientX,
      startY: e.clientY,
      orig: { ...sel },
    };
    const onMove = (ev: PointerEvent) => handlePointerMoveGlobal(ev.clientX, ev.clientY);
    const onUp = () => {
      handlePointerUpGlobal();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
  };

  // Compute smart toolbar position (below selection, or above if near bottom edge)
  const toolbarPos = useMemo(() => {
    if (!sel || sel.w < 6 || sel.h < 6) return null;
    const vw = window.innerWidth || 1280;
    const vh = window.innerHeight || 720;
    const estimatedW = 540;
    const estimatedH = tool !== "select" ? 90 : 48;
    const left = Math.max(12, Math.min(sel.x + sel.w - estimatedW, vw - estimatedW - 12));
    const belowY = sel.y + sel.h + 10;
    const aboveY = sel.y - estimatedH - 10;
    const top =
      belowY + estimatedH <= vh - 8
        ? belowY
        : aboveY >= 8
          ? aboveY
          : Math.max(12, sel.y + sel.h - estimatedH - 10);
    return { left, top };
  }, [sel, tool]);

  const handles: Array<{ id: HandleId; left: number; top: number; cursor: string }> = useMemo(() => {
    if (!sel || sel.w < 6 || sel.h < 6 || isDraggingSel) return [];
    const { x, y, w, h } = sel;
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
  }, [isDraggingSel, sel]);

  const peers = session?.peers ?? [];
  const showLoupe = Boolean(cursor && imgReady && (!sel || isDraggingSel));
  const loupeLeft = cursor ? (cursor.x + 152 > window.innerWidth ? cursor.x - 138 : cursor.x + 22) : 0;
  const loupeTop = cursor ? (cursor.y + 172 > window.innerHeight ? cursor.y - 166 : cursor.y + 22) : 0;

  return (
    <div
      className="snip-root"
      onContextMenu={(e) => {
        e.preventDefault();
        if (sel) {
          setSel(null);
          setAnnotations([]);
          setDraftAnn(null);
          setTool("select");
          setPeerMenuOpen(false);
        } else {
          handleCancel();
        }
      }}
      onDoubleClick={(e) => {
        if (!sel) {
          setSel({ x: 0, y: 0, w: window.innerWidth, h: window.innerHeight });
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
      <canvas
        ref={canvasRef}
        className="snip-canvas"
        style={{
          cursor: !sel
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
      {!sel && (
        <div className="snip-hint-pill">
          <span className="snip-hint-dot" />
          <span>
            拖拽框选截图区域 · <span style={{ opacity: 0.72 }}>双击或 Space 全屏</span> ·{" "}
            <span style={{ opacity: 0.72 }}>右键 / Esc 取消</span>
          </span>
        </div>
      )}

      {/* Selection dimension badge */}
      {sel && sel.w >= 6 && sel.h >= 6 && (
        <div
          className="snip-dim-badge"
          style={{
            left: Math.max(8, sel.x),
            top: sel.y >= 30 ? sel.y - 26 : sel.y + 8,
          }}
        >
          {Math.round(sel.w)} × {Math.round(sel.h)}
        </div>
      )}

      {/* 8 precision resize handles */}
      {handles.map((h) => (
        <div
          key={h.id}
          onPointerDown={startResize(h.id)}
          className="snip-handle"
          style={{ left: h.left, top: h.top, cursor: h.cursor }}
        />
      ))}

      {/* 4× Pixel Magnifier Loupe */}
      {showLoupe && cursor && (
        <div className="snip-loupe" style={{ left: loupeLeft, top: loupeTop }}>
          <canvas ref={loupeRef} width={116} height={116} className="snip-loupe-canvas" />
          <div className="snip-loupe-meta">
            <span>
              {Math.round(cursor.x)},{Math.round(cursor.y)}
            </span>
            <span>
              <span className="snip-loupe-swatch" style={{ backgroundColor: pixelHex }} />
              {pixelHex}
            </span>
          </div>
        </div>
      )}

      {/* Braun × Teenage Engineering Floating Annotation & Action Toolbar */}
      {sel && sel.w >= 6 && sel.h >= 6 && !isDraggingSel && toolbarPos && (
        <div
          className="snip-toolbar-wrap"
          style={{ left: toolbarPos.left, top: toolbarPos.top }}
          onPointerDown={(e) => e.stopPropagation()}
        >
          {/* Main toolbar row */}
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
              onClick={() => setAnnotations((prev) => prev.slice(0, -1))}
              className="snip-tool-btn"
            >
              <Undo2 size={15} />
            </button>

            {annotations.length > 0 && (
              <button
                type="button"
                title="清空标注"
                onClick={() => setAnnotations([])}
                className="snip-tool-btn danger"
              >
                <Trash2 size={14} />
              </button>
            )}

            <div className="snip-divider" />

            {/* Pin Locally */}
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

            {/* 1-Click Pin to Peer */}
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
                  <span style={{ maxWidth: 92, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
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
                        <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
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

            {/* Save PNG */}
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleSave()}
              title="保存为 PNG (Ctrl+S)"
              className="snip-tool-btn"
            >
              <Download size={15} />
            </button>

            {/* Copy to Clipboard (+ Cross-Machine Sync) */}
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

            {/* Confirm checkmark alias for copy */}
            <button
              type="button"
              disabled={busy}
              onClick={() => void handleCopy()}
              title="完成并复制"
              className="snip-tool-btn ok"
            >
              <Check size={15} />
            </button>

            {/* Cancel */}
            <button
              type="button"
              onClick={handleCancel}
              title="取消 (Esc)"
              className="snip-tool-btn danger"
            >
              <X size={15} />
            </button>
          </div>

          {/* Sub-bar: Stroke thickness & color swatches when an annotation tool is active */}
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
