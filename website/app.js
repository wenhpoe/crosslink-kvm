(() => {
  const REPO = "wenhpoe/crosslink-kvm";
  const FALLBACK_VERSION = "0.2.4";

  // -------------------------------------------------------------------------
  // 1. Theme Switcher (Anodized Silver Light <-> Precision Obsidian Dark)
  // -------------------------------------------------------------------------
  const html = document.documentElement;
  const savedTheme = localStorage.getItem("crosslink-site-theme");
  const prefersDark =
    window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches;
  html.setAttribute("data-theme", savedTheme || (prefersDark ? "dark" : "light"));

  const themeBtn = document.getElementById("theme-toggle");
  if (themeBtn) {
    themeBtn.addEventListener("click", () => {
      const next = html.getAttribute("data-theme") === "dark" ? "light" : "dark";
      html.setAttribute("data-theme", next);
      localStorage.setItem("crosslink-site-theme", next);
    });
  }

  // -------------------------------------------------------------------------
  // 2. Scroll Reveal & Spotlight Card Pointer Glow
  // -------------------------------------------------------------------------
  const revealEls = document.querySelectorAll(".reveal");
  if ("IntersectionObserver" in window) {
    const io = new IntersectionObserver(
      (entries) => {
        entries.forEach((e) => {
          if (e.isIntersecting) {
            e.target.classList.add("in-view");
            io.unobserve(e.target);
          }
        });
      },
      { threshold: 0.08, rootMargin: "0px 0px -30px 0px" }
    );
    revealEls.forEach((el) => io.observe(el));
  } else {
    revealEls.forEach((el) => el.classList.add("in-view"));
  }

  document.querySelectorAll(".spotlight-card").forEach((card) => {
    card.addEventListener("pointermove", (ev) => {
      const rect = card.getBoundingClientRect();
      card.style.setProperty("--mx", `${ev.clientX - rect.left}px`);
      card.style.setProperty("--my", `${ev.clientY - rect.top}px`);
    });
  });

  // -------------------------------------------------------------------------
  // 3. OS Detection + Live GitHub Releases API Hydration
  // -------------------------------------------------------------------------
  function detectOS() {
    const ua = (navigator.userAgent || "").toLowerCase();
    const plat = (navigator.platform || "").toLowerCase();
    if (ua.includes("mac") || plat.includes("mac")) return "macos";
    if (ua.includes("win") || plat.includes("win")) return "windows";
    if (ua.includes("linux") || plat.includes("linux")) return "linux";
    return "windows";
  }

  function formatMB(bytes) {
    if (!bytes || bytes <= 0) return "";
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  const userOs = detectOS();
  document.querySelectorAll("[data-os-card]").forEach((card) => {
    if (card.getAttribute("data-os-card") === userOs) {
      card.classList.add("recommended");
    }
  });

  function applyHeroPrimaryCTA(version, links) {
    const btn = document.getElementById("hero-primary-dl");
    const icon = document.getElementById("hero-os-icon");
    const label = document.getElementById("hero-primary-label");
    const meta = document.getElementById("hero-primary-meta");
    const navQuick = document.getElementById("nav-quick-dl");
    if (!btn || !icon || !label || !meta) return;

    const OS_SVGS = {
      macos:
        '<svg viewBox="0 0 24 24" width="18" height="18" fill="currentColor" aria-hidden="true"><path d="M18.71 19.5c-.83 1.24-1.71 2.45-3.05 2.47-1.34.03-1.77-.79-3.29-.79-1.53 0-2 .77-3.27.82-1.31.05-2.3-1.32-3.14-2.53C4.25 17 2.94 12.45 4.7 9.39c.87-1.52 2.43-2.48 4.12-2.51 1.28-.02 2.5.87 3.29.87.78 0 2.26-1.07 3.81-.91.65.03 2.47.26 3.64 1.98-.09.06-2.17 1.28-2.15 3.81.03 3.02 2.65 4.03 2.68 4.04-.03.07-.42 1.44-1.38 2.83M15.97 6.33c.67-.81 1.12-1.94 1-3.08-.96.04-2.13.64-2.82 1.45-.61.7-1.15 1.86-1.01 2.97 1.07.08 2.16-.54 2.83-1.34z"/></svg>',
      windows:
        '<svg viewBox="0 0 24 24" width="17" height="17" fill="currentColor" aria-hidden="true"><path d="M3 3h8.5v8.5H3V3zm9.5 0H21v8.5h-8.5V3zM3 12.5h8.5V21H3v-8.5zm9.5 0H21V21h-8.5v-8.5z"/></svg>',
      linux:
        '<svg viewBox="0 0 24 24" width="18" height="18" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="3"/><path d="M7 9l3 3-3 3"/><path d="M13 15h4"/></svg>',
    };

    if (userOs === "macos") {
      icon.innerHTML = OS_SVGS.macos;
      label.textContent = "下载 macOS 通用安装包";
      meta.textContent = `Apple Silicon & Intel · .dmg · v${version}${
        links.macDmgSize ? ` · ${links.macDmgSize}` : ""
      }`;
      btn.setAttribute("href", links.macDmg);
      if (navQuick) navQuick.textContent = "下载 macOS 版";
    } else if (userOs === "linux") {
      icon.innerHTML = OS_SVGS.linux;
      label.textContent = "下载 Linux AppImage";
      meta.textContent = `X11 / Wayland x64 · v${version}${
        links.linuxAppImageSize ? ` · ${links.linuxAppImageSize}` : ""
      }`;
      btn.setAttribute("href", links.linuxAppImage);
      if (navQuick) navQuick.textContent = "下载 Linux 版";
    } else {
      icon.innerHTML = OS_SVGS.windows;
      label.textContent = "下载 Windows 安装包";
      meta.textContent = `Windows 10 / 11 x64 · .exe · v${version}${
        links.winExeSize ? ` · ${links.winExeSize}` : ""
      }`;
      btn.setAttribute("href", links.winExe);
      if (navQuick) navQuick.textContent = "下载 Windows 版";
    }
  }

  const defaultLinks = {
    macDmg: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_${FALLBACK_VERSION}_universal.dmg`,
    macTar: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_universal.app.tar.gz`,
    winExe: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_${FALLBACK_VERSION}_x64-setup.exe`,
    winMsi: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_${FALLBACK_VERSION}_x64_en-US.msi`,
    linuxAppImage: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_${FALLBACK_VERSION}_amd64.AppImage`,
    linuxDeb: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM_${FALLBACK_VERSION}_amd64.deb`,
    linuxRpm: `https://github.com/${REPO}/releases/download/v${FALLBACK_VERSION}/CrossLink.KVM-${FALLBACK_VERSION}-1.x86_64.rpm`,
    macDmgSize: "14.6 MB",
    winExeSize: "4.7 MB",
    linuxAppImageSize: "82.9 MB",
  };
  applyHeroPrimaryCTA(FALLBACK_VERSION, defaultLinks);

  function setHrefAndSize(linkId, sizeId, asset) {
    if (!asset) return;
    const a = document.getElementById(linkId);
    const s = document.getElementById(sizeId);
    if (a) a.setAttribute("href", asset.browser_download_url);
    if (s && asset.size) s.textContent = formatMB(asset.size);
  }

  function extractBulletsFromMarkdown(body) {
    if (!body) return [];
    const lines = body
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter((l) => l.startsWith("- ") || l.startsWith("* "))
      .map((l) =>
        l
          .replace(/^[-*]\s+/, "")
          .replace(/\*\*(.+?)\*\*/g, "$1")
          .replace(/`(.+?)`/g, "$1")
      );
    return lines.slice(0, 4);
  }

  async function hydrateFromGitHub() {
    try {
      const res = await fetch(`https://api.github.com/repos/${REPO}/releases?per_page=5`, {
        headers: { Accept: "application/vnd.github+json" },
      });
      if (!res.ok) return;
      const releases = await res.json();
      if (!Array.isArray(releases) || releases.length === 0) return;

      const latest = releases.find((r) => !r.draft && !r.prerelease) || releases[0];
      const tag = latest.tag_name || `v${FALLBACK_VERSION}`;
      const ver = tag.replace(/^v/, "");

      const navTag = document.getElementById("nav-version-tag");
      const heroBadge = document.getElementById("hero-release-badge");
      const dlMeta = document.getElementById("download-release-meta");
      if (navTag) navTag.textContent = tag;
      if (heroBadge) heroBadge.textContent = `RELEASE ${tag} · LATEST`;
      if (dlMeta) dlMeta.textContent = `当前最新：${tag}`;

      const assets = Array.isArray(latest.assets) ? latest.assets : [];
      const findAsset = (pred) => assets.find((a) => pred((a.name || "").toLowerCase()));

      const macDmg = findAsset((n) => n.endsWith(".dmg"));
      const macTar = findAsset((n) => n.endsWith(".app.tar.gz"));
      const winExe = findAsset((n) => n.endsWith("-setup.exe") || n.endsWith(".exe"));
      const winMsi = findAsset((n) => n.endsWith(".msi"));
      const linuxAppImage = findAsset((n) => n.endsWith(".appimage"));
      const linuxDeb = findAsset((n) => n.endsWith(".deb"));
      const linuxRpm = findAsset((n) => n.endsWith(".rpm"));

      setHrefAndSize("dl-macos-dmg", "size-macos-dmg", macDmg);
      setHrefAndSize("dl-macos-tar", "size-macos-tar", macTar);
      setHrefAndSize("dl-win-exe", "size-win-exe", winExe);
      setHrefAndSize("dl-win-msi", "size-win-msi", winMsi);
      setHrefAndSize("dl-linux-appimage", "size-linux-appimage", linuxAppImage);
      setHrefAndSize("dl-linux-deb", "size-linux-deb", linuxDeb);
      setHrefAndSize("dl-linux-rpm", "size-linux-rpm", linuxRpm);

      applyHeroPrimaryCTA(ver, {
        macDmg: macDmg ? macDmg.browser_download_url : defaultLinks.macDmg,
        winExe: winExe ? winExe.browser_download_url : defaultLinks.winExe,
        linuxAppImage: linuxAppImage
          ? linuxAppImage.browser_download_url
          : defaultLinks.linuxAppImage,
        macDmgSize: macDmg ? formatMB(macDmg.size) : defaultLinks.macDmgSize,
        winExeSize: winExe ? formatMB(winExe.size) : defaultLinks.winExeSize,
        linuxAppImageSize: linuxAppImage
          ? formatMB(linuxAppImage.size)
          : defaultLinks.linuxAppImageSize,
      });

      // Render live changelog timeline
      const clContainer = document.getElementById("changelog-list");
      const validReleases = releases.filter((r) => !r.draft).slice(0, 4);
      if (clContainer && validReleases.length > 0) {
        clContainer.innerHTML = "";
        validReleases.forEach((rel, idx) => {
          const card = document.createElement("article");
          card.className = "changelog-card";
          const pubDate = rel.published_at ? rel.published_at.slice(0, 10) : "";
          const headline =
            (rel.body || "")
              .split(/\r?\n/)
              .find((l) => l.trim().startsWith("## "))
              ?.replace(/^##\s*/, "")
              .replace(/^CrossLink KVM v[\d.]+\s*[—-]\s*/, "") ||
            rel.name ||
            rel.tag_name;
          const bullets = extractBulletsFromMarkdown(rel.body);

          const head = document.createElement("div");
          head.className = "cl-head";
          head.innerHTML = `
            <div class="cl-ver">
              <span class="chip ${idx === 0 ? "orange" : ""} mono">${rel.tag_name}</span>
              <strong></strong>
            </div>
            <a class="mono cl-date" target="_blank" rel="noopener noreferrer"></a>
          `;
          head.querySelector("strong").textContent = headline;
          const dateLink = head.querySelector(".cl-date");
          dateLink.textContent = `${pubDate || "RELEASE"} ↗`;
          dateLink.href = rel.html_url;
          card.appendChild(head);

          if (bullets.length > 0) {
            const ul = document.createElement("ul");
            ul.className = "cl-bullets";
            bullets.forEach((b) => {
              const li = document.createElement("li");
              li.textContent = b;
              ul.appendChild(li);
            });
            card.appendChild(ul);
          }
          clContainer.appendChild(card);
        });
      }
    } catch {
      // Quietly keep clean v0.2.4 static fallback if offline or API rate-limited
    }
  }

  hydrateFromGitHub();

  // -------------------------------------------------------------------------
  // 4. Interactive Dual-Screen Spatial Desk Simulator
  // -------------------------------------------------------------------------
  const desk = document.getElementById("desk-surface");
  const winDisp = document.getElementById("sim-win-display");
  const macDisp = document.getElementById("sim-mac-display");
  const portalSeam = document.getElementById("portal-seam");
  const finderWin = document.getElementById("sim-mac-finder");
  const finderList = document.getElementById("sim-finder-list");
  const ghostLayer = document.getElementById("sim-ghost-layer");
  const cursorDot = document.getElementById("sim-cursor-dot");
  const dragCard = document.getElementById("sim-drag-card");
  const dragName = document.getElementById("sim-drag-name");
  const dragReady = document.getElementById("sim-drag-ready");
  const dragFill = document.getElementById("sim-drag-fill");
  const dropToast = document.getElementById("sim-drop-toast");
  const toastTitle = document.getElementById("sim-toast-title");
  const toastPath = document.getElementById("sim-toast-path");
  const dropRipple = document.getElementById("sim-drop-ripple");
  const telemetry = document.getElementById("sim-telemetry");
  const playBtn = document.getElementById("sim-play-btn");
  const resetBtn = document.getElementById("sim-reset-btn");

  let selectedFile = { name: "设计稿_v4.fig", size: "18.4 MB" };
  let simRunning = false;
  let lastSide = "win";

  document.querySelectorAll(".sim-file-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      document.querySelectorAll(".sim-file-item").forEach((b) => b.classList.remove("active"));
      btn.classList.add("active");
      selectedFile = {
        name: btn.getAttribute("data-file") || "设计稿_v4.fig",
        size: btn.getAttribute("data-size") || "18.4 MB",
      };
      if (!simRunning) runDropDemo();
    });
  });

  if (desk && winDisp && macDisp && portalSeam) {
    desk.addEventListener("pointermove", (ev) => {
      if (simRunning) return;
      const rect = desk.getBoundingClientRect();
      const relX = (ev.clientX - rect.left) / rect.width;
      const side = relX > 0.5 ? "mac" : "win";
      if (side !== lastSide) {
        lastSide = side;
        portalSeam.classList.add("firing");
        window.setTimeout(() => portalSeam.classList.remove("firing"), 420);
      }
      winDisp.classList.toggle("active-focus", side === "win");
      macDisp.classList.toggle("active-focus", side === "mac");
      if (telemetry) {
        const ms = (0.31 + Math.random() * 0.14).toFixed(2);
        telemetry.textContent =
          side === "mac"
            ? `ACTIVE: MACBOOK AIR · UDP ${ms} ms · CHACHA20`
            : `ACTIVE: WIN-HOST · RAW INPUT READY · ${ms} ms`;
      }
    });
  }

  function setGhostPos(pctX, pctY) {
    if (!cursorDot || !dragCard) return;
    cursorDot.style.left = `${pctX}%`;
    cursorDot.style.top = `${pctY}%`;
    dragCard.style.left = `${pctX}%`;
    dragCard.style.top = `${pctY}%`;
    dragCard.style.transform = pctX > 66 ? "translate(-258px, 16px)" : "translate(18px, 16px)";
  }

  function runDropDemo() {
    if (simRunning || !ghostLayer || !finderWin || !finderList) return;
    simRunning = true;
    if (playBtn) playBtn.disabled = true;

    if (dropToast) dropToast.classList.remove("visible");
    if (dropRipple) dropRipple.classList.remove("fire");
    if (dragName) dragName.textContent = selectedFile.name;
    if (dragReady) dragReady.textContent = "32%";
    if (dragFill) dragFill.style.width = "32%";

    winDisp?.classList.add("active-focus");
    macDisp?.classList.remove("active-focus");
    ghostLayer.classList.add("active");

    const startX = 18;
    const startY = 48;
    const endX = 76;
    const endY = 55;
    const duration = 1450;
    const t0 = performance.now();
    let crossed = false;

    function frame(now) {
      const p = Math.min(1, (now - t0) / duration);
      // Smooth easeInOutCubic
      const ease = p < 0.5 ? 4 * p * p * p : 1 - Math.pow(-2 * p + 2, 3) / 2;
      const x = startX + (endX - startX) * ease;
      const y = startY + (endY - startY) * ease + Math.sin(p * Math.PI) * -6;
      setGhostPos(x, y);

      const pct = Math.min(100, Math.round(20 + p * 95));
      if (dragFill) dragFill.style.width = `${pct}%`;
      if (dragReady) dragReady.textContent = pct >= 100 ? "已就绪 ✓" : `${pct}%`;

      if (!crossed && x >= 49) {
        crossed = true;
        portalSeam?.classList.add("firing");
        winDisp?.classList.remove("active-focus");
        macDisp?.classList.add("active-focus");
        if (telemetry) {
          telemetry.textContent = `PORTAL CROSSING · STREAMING ${selectedFile.size} · SHA-256`;
        }
        window.setTimeout(() => portalSeam?.classList.remove("firing"), 500);
      }

      if (x >= 60) {
        finderWin.classList.add("drop-target-hot");
      }

      if (p < 1) {
        requestAnimationFrame(frame);
      } else {
        // Release & Drop into Finder!
        ghostLayer.classList.remove("active");
        finderWin.classList.remove("drop-target-hot");

        if (dropRipple) {
          dropRipple.classList.remove("fire");
          void dropRipple.offsetWidth;
          dropRipple.classList.add("fire");
        }

        const existing = finderList.querySelector(`[data-dropped="${selectedFile.name}"]`);
        if (existing) existing.remove();
        const row = document.createElement("div");
        row.className = "finder-row just-dropped";
        row.setAttribute("data-dropped", selectedFile.name);
        row.innerHTML = `<span>✨</span><span></span><span class="mono muted"></span>`;
        row.children[1].textContent = selectedFile.name;
        row.children[2].textContent = `${selectedFile.size} · 刚刚`;
        finderList.prepend(row);

        if (toastTitle) {
          toastTitle.textContent = "跨屏拖放成功 · 已放入目录 ~/Documents/项目素材";
        }
        if (toastPath) {
          toastPath.textContent = `📁 /Users/alex/Documents/项目素材/${selectedFile.name}`;
        }
        if (dropToast) dropToast.classList.add("visible");
        if (telemetry) {
          telemetry.textContent = "DELIVERED · SHA-256 VERIFIED · ~/Documents/项目素材";
        }

        window.setTimeout(() => {
          simRunning = false;
          if (playBtn) playBtn.disabled = false;
        }, 650);
      }
    }

    requestAnimationFrame(frame);
  }

  function resetDemo() {
    simRunning = false;
    if (playBtn) playBtn.disabled = false;
    ghostLayer?.classList.remove("active");
    finderWin?.classList.remove("drop-target-hot");
    dropToast?.classList.remove("visible");
    dropRipple?.classList.remove("fire");
    finderList?.querySelectorAll("[data-dropped]").forEach((el) => el.remove());
    if (telemetry) telemetry.textContent = "UDP FAST LANE · 0.38 ms · CHACHA20-AEAD";
  }

  if (playBtn) playBtn.addEventListener("click", runDropDemo);
  if (resetBtn) resetBtn.addEventListener("click", resetDemo);

  // Run one subtle showcase choreography shortly after page settles
  window.setTimeout(() => {
    if (!simRunning) runDropDemo();
  }, 1500);

  // -------------------------------------------------------------------------
  // 5. Interactive 5x3 Spatial Matrix OLED Playground
  // -------------------------------------------------------------------------
  const matrix = document.getElementById("oled-matrix");
  const peerChip = document.getElementById("oled-peer-chip");
  const edgeReadout = document.getElementById("oled-edge-readout");

  const edgeLabels = {
    left: "LINK: ← LEFT",
    right: "LINK: RIGHT →",
    top: "LINK: ↑ TOP",
    bottom: "LINK: ↓ BOTTOM",
  };
  const slotTexts = {
    left: "← LEFT",
    right: "RIGHT →",
    top: "↑ TOP",
    bottom: "↓ BOTTOM",
  };

  if (matrix && peerChip) {
    matrix.querySelectorAll(".drop-zone").forEach((slot) => {
      slot.addEventListener("click", () => {
        const pos = slot.getAttribute("data-pos");
        if (!pos) return;
        matrix.querySelectorAll(".drop-zone").forEach((s) => {
          const sp = s.getAttribute("data-pos");
          s.classList.remove("occupied");
          if (sp && s !== slot) {
            s.textContent = slotTexts[sp] || sp;
          }
        });
        slot.textContent = "";
        slot.classList.add("occupied");
        slot.appendChild(peerChip);
        if (edgeReadout && edgeLabels[pos]) {
          edgeReadout.textContent = edgeLabels[pos];
        }
      });
    });
  }
})();
