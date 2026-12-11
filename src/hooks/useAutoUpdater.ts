import { useCallback, useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { check, Update } from "@tauri-apps/plugin-updater";
import { relaunch } from "@tauri-apps/plugin-process";

export type UpdateStatus =
  | "idle"
  | "checking"
  | "up-to-date"
  | "available"
  | "downloading"
  | "installing"
  | "error";

export interface UpdateSummary {
  version: string;
  date?: string;
  body?: string;
}

export interface AutoUpdaterState {
  currentVersion: string;
  status: UpdateStatus;
  availableUpdate: UpdateSummary | null;
  downloadProgress: number;
  downloadedBytes: number;
  totalBytes: number;
  error: string | null;
  lastCheckedAt: string | null;
  modalOpen: boolean;
  setModalOpen: (open: boolean) => void;
  checkForUpdate: (silent?: boolean) => Promise<void>;
  installUpdate: () => Promise<void>;
}

function nowTimeStr(): string {
  const d = new Date();
  return d.toLocaleTimeString("zh-CN", { hour12: false });
}

export function useAutoUpdater(autoCheckEnabled: boolean): AutoUpdaterState {
  const [currentVersion, setCurrentVersion] = useState("0.2.7");
  const [status, setStatus] = useState<UpdateStatus>("idle");
  const [availableUpdate, setAvailableUpdate] = useState<UpdateSummary | null>(null);
  const [downloadProgress, setDownloadProgress] = useState(0);
  const [downloadedBytes, setDownloadedBytes] = useState(0);
  const [totalBytes, setTotalBytes] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [lastCheckedAt, setLastCheckedAt] = useState<string | null>(null);
  const [modalOpen, setModalOpen] = useState(false);

  const pendingUpdateRef = useRef<Update | null>(null);
  const initialCheckedRef = useRef(false);

  useEffect(() => {
    getVersion()
      .then((v) => setCurrentVersion(v))
      .catch(() => {});
  }, []);

  const checkForUpdate = useCallback(async (silent = false) => {
    setStatus("checking");
    if (!silent) {
      setError(null);
    }
    try {
      const update = await check();
      setLastCheckedAt(nowTimeStr());
      if (update) {
        pendingUpdateRef.current = update;
        setAvailableUpdate({
          version: update.version,
          date: update.date,
          body: update.body,
        });
        setStatus("available");
        if (!silent) {
          setModalOpen(true);
        }
      } else {
        pendingUpdateRef.current = null;
        setAvailableUpdate(null);
        setStatus("up-to-date");
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setLastCheckedAt(nowTimeStr());
      if (silent) {
        // Keep UI calm when offline or before first release is published.
        setStatus("idle");
      } else {
        setError(msg);
        setStatus("error");
      }
    }
  }, []);

  useEffect(() => {
    if (!autoCheckEnabled || initialCheckedRef.current) return;
    initialCheckedRef.current = true;
    const timer = window.setTimeout(() => {
      checkForUpdate(true);
    }, 3500);
    return () => window.clearTimeout(timer);
  }, [autoCheckEnabled, checkForUpdate]);

  const installUpdate = useCallback(async () => {
    const update = pendingUpdateRef.current;
    if (!update) return;
    setError(null);
    setStatus("downloading");
    setDownloadProgress(0);
    setDownloadedBytes(0);
    setTotalBytes(0);

    try {
      let downloaded = 0;
      let total = 0;
      await update.downloadAndInstall((event) => {
        if (event.event === "Started") {
          total = event.data.contentLength ?? 0;
          setTotalBytes(total);
        } else if (event.event === "Progress") {
          downloaded += event.data.chunkLength;
          setDownloadedBytes(downloaded);
          if (total > 0) {
            setDownloadProgress(Math.min(100, Math.round((downloaded / total) * 100)));
          }
        } else if (event.event === "Finished") {
          setDownloadProgress(100);
          setStatus("installing");
        }
      });
      await relaunch();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      setError(msg);
      setStatus("error");
    }
  }, []);

  return {
    currentVersion,
    status,
    availableUpdate,
    downloadProgress,
    downloadedBytes,
    totalBytes,
    error,
    lastCheckedAt,
    modalOpen,
    setModalOpen,
    checkForUpdate,
    installUpdate,
  };
}
