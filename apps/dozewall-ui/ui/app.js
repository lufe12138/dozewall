(() => {
  "use strict";

  // ==================== Native Rust IPC RPC Bridge ====================
  let nextRpcId = 1;
  const pendingRpc = new Map();

  window.__dozewallReply = (resp) => {
    const entry = pendingRpc.get(resp.id);
    if (!entry) return;
    pendingRpc.delete(resp.id);
    if (resp.ok) {
      entry.resolve(resp.data);
      const completedAction = entry.action;
      const completedData = resp.data;
      setTimeout(() => maybeScheduleAutoPushForAction(completedAction, completedData), 0);
    } else {
      entry.reject(new Error(resp.error || "操作失败"));
    }
  };

  window.__dozewallEvent = (ev) => {
    if (ev.event === "download_progress" && ev.payload) {
      const { remote_id, percent } = ev.payload;
      state.downloadProgress.set(remote_id, percent);
      if (state.activeView === "discover") renderDiscoverView();
    } else if (ev.event === "update_progress" && ev.payload) {
      state.updateInstalling = true;
      state.updateProgress = {
        stage: ev.payload.stage || "downloading",
        percent: Number(ev.payload.percent || 0),
      };
      renderUpdateSection();
    } else if (ev.event === "sync_progress" && ev.payload) {
      state.syncRunning = true;
      state.syncProgress = {
        stage: ev.payload.stage || "syncing",
        detail: ev.payload.detail || "正在同步...",
        percent: Number(ev.payload.percent || 0),
      };
      renderSyncView();
    }
  };

  function invoke(action, payload = {}) {
    return new Promise((resolve, reject) => {
      if (!window.ipc || typeof window.ipc.postMessage !== "function") {
        reject(new Error("未连接到本地宿主引擎"));
        return;
      }
      const id = nextRpcId++;
      pendingRpc.set(id, { resolve, reject, action });
      window.ipc.postMessage(JSON.stringify({ id, action, payload }));
    });
  }

  // ==================== Live Application State ====================
  const state = {
    activeView: "library",
    version: "0.7.4",
    platform: "windows",
    isInstalledMode: false,
    uninstallMode: "portable",
    appDataDirDisplay: "",
    uninstalling: false,
    defaultManifestUrl: "",
    daemonOnline: false,
    diagnostics: null,
    config: null,
    wallpapersDirDisplay: "",
    wallpapersBytes: 0,
    isCustomWallpapersDir: false,
    cacheBytes: 0,
    cacheDirDisplay: "",
    hasSyncPassword: false,
    syncRunning: false,
    syncActiveMode: null,
    syncTesting: false,
    syncProgress: null,
    syncFeedback: null,
    syncServerFeedback: null,
    syncFormExpanded: null,
    syncPendingAutoPush: false,
    logLines: [],
    logReportText: "",
    logsDirDisplay: "",
    logsBytes: 0,
    logFilter: "all",
    logsLoadedOnce: false,
    selectedDisplayId: null,
    libraryFilter: "all",
    libraryQuery: "",
    discoverSource: "all",
    discoverCat: "all",
    discoverQuery: "",
    discoverLoading: false,
    discoverLoadedOnce: false,
    discoverItems: [],
    discoverSummaries: [],
    downloadProgress: new Map(),
    inspectorWpId: null,
    draftScale: "Fill",
    draftVolume: 0,
    onboardingStep: 1,
    updateChecking: false,
    updateInstalling: false,
    updateProgress: null,
    updateResult: null,
    updateError: null,
    recordingHotkeyField: null,
  };

  const $ = (sel) => document.querySelector(sel);
  const $$ = (sel) => Array.from(document.querySelectorAll(sel));

  let toastTimer = null;
  function hideToast() {
    clearTimeout(toastTimer);
    $("#toast").classList.remove("show");
  }
  function showToast(msg) {
    const el = $("#toast");
    el.textContent = msg;
    el.classList.add("show");
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => el.classList.remove("show"), 2400);
  }

  function formatMb(bytes) {
    if (bytes == null || Number.isNaN(bytes)) return "—";
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  function escapeHtml(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function getDisplays() {
    return state.diagnostics?.displays || [];
  }

  function getSelectedDisplay() {
    const list = getDisplays();
    if (list.length === 0) return null;
    const found = list.find((d) => d.display.id === state.selectedDisplayId);
    if (found) return found;
    state.selectedDisplayId = list[0].display.id;
    return list[0];
  }

  function getLibrary() {
    return state.config?.local_library || [];
  }

  function findLocalByPath(path) {
    if (!path) return null;
    return getLibrary().find((w) => w.path === path) || null;
  }

  function findLocalById(id) {
    return getLibrary().find((w) => w.id === id) || null;
  }

  function getMonitorStatusLabel(snap) {
    if (!snap.desired_wallpaper) return "系统原底图";
    if (snap.target_state === "suspended_zero_vram") return "深度休眠";
    if (snap.target_state === "paused_keep_frame") {
      if (snap.desired_wallpaper.kind?.type === "static_image") return "静态保帧";
      return state.diagnostics?.manual_paused ? "手动暂停保帧" : "遮挡/省电保帧";
    }
    return "硬解播放中";
  }

  function buildLocalMediaPreviewHtml(item, className = "") {
    const cls = className ? ` class="${className}"` : "";
    if (item.thumbnail_path) {
      return `<img${cls} src="media/${encodeURIComponent(item.id)}?thumb=1" alt="${escapeHtml(item.title)}" loading="lazy" />`;
    }
    if (item.kind === "video") {
      return `<video${cls} src="media/${encodeURIComponent(item.id)}#t=0.1" muted playsinline preload="metadata"></video>`;
    }
    return `<img${cls} src="media/${encodeURIComponent(item.id)}" alt="${escapeHtml(item.title)}" loading="lazy" />`;
  }

  // ==================== Theme & Accent Application ====================
  function applyThemeVisual(themeChoice, accentChoice) {
    const resolved =
      themeChoice === "system"
        ? window.matchMedia("(prefers-color-scheme: dark)").matches
          ? "dark"
          : "light"
        : themeChoice || "light";

    document.documentElement.dataset.theme = resolved;
    document.documentElement.dataset.accent = accentChoice || "blue";

    $$("#theme-picker .theme-opt").forEach((b) =>
      b.classList.toggle("active", b.dataset.themeChoice === (themeChoice || "light"))
    );
    $$("[data-quick-theme]").forEach((b) =>
      b.classList.toggle("active", b.dataset.quickTheme === resolved)
    );
    $$("#accent-picker .accent-dot").forEach((b) =>
      b.classList.toggle("active", b.dataset.accentChoice === (accentChoice || "blue"))
    );
  }

  async function saveUiPref(patch, toastLabel) {
    if (!state.config) return;
    const nextUi = { ...state.config.ui, ...patch };
    state.config.ui = nextUi;
    applyThemeVisual(nextUi.theme, nextUi.accent);
    try {
      const res = await invoke("update_ui_preferences", nextUi);
      if (res?.config) state.config = res.config;
      if (toastLabel) showToast(toastLabel);
    } catch (err) {
      showToast(`保存外观设置失败：${err.message}`);
    }
  }

  // ==================== Navigation ====================
  const VIEW_TITLES = {
    library: "我的壁纸",
    discover: "发现壁纸",
    displays: "多屏管理",
    power: "智能休眠",
    extensions: "壁纸源与扩展",
    "ext-playlist": "定时轮播",
    "ext-daynight": "日夜切换",
    "ext-hotkeys": "全局快捷键",
    "ext-sync": "云端同步",
    general: "通用与外观",
  };

  function switchView(viewId) {
    state.activeView = viewId;
    $$(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.view === viewId));
    $$(".view-section").forEach((s) => s.classList.toggle("active", s.id === `view-${viewId}`));
    $("#topbar-title").textContent = VIEW_TITLES[viewId] || "DozeWall";
    $("#topbar-library-tools").style.display = viewId === "library" ? "flex" : "none";
    $("#topbar-discover-tools").style.display = viewId === "discover" ? "flex" : "none";
    $("#topbar-power-tools").style.display = viewId === "power" ? "flex" : "none";
    closeDrawer();
    hideToast();

    if (viewId === "discover" && !state.discoverLoadedOnce) {
      loadDiscoverCatalog();
    }
    if (
      viewId === "power" ||
      viewId === "displays" ||
      viewId === "ext-daynight" ||
      viewId === "ext-hotkeys" ||
      (viewId === "general" && state.platform !== "macos")
    ) {
      refreshDaemonState();
    }
    if (viewId === "power") {
      loadDiagnosticsBundle();
    }
  }

  $$(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => switchView(btn.dataset.view));
  });

  // ==================== Renderers ====================
  function renderDaemonChrome() {
    const dot = $("#daemon-dot");
    const banner = $("#offline-banner");
    const displays = getDisplays();
    $("#nav-displays-count").textContent = `${displays.length} 屏`;

    if (!state.daemonOnline || !state.diagnostics) {
      dot.className = "status-dot offline";
      $("#daemon-title").textContent = "后台守护未运行";
      $("#daemon-desc").textContent = "点击此处或顶部按钮拉起";
      banner.classList.add("visible");
      return;
    }

    banner.classList.remove("visible");
    const pwsBytes =
      state.diagnostics.daemon_private_working_set_bytes ??
      state.diagnostics.daemon_working_set_bytes;
    const allSuspended =
      displays.some((d) => d.desired_wallpaper) &&
      displays
        .filter((d) => d.desired_wallpaper)
        .every((d) => d.target_state === "suspended_zero_vram");

    if (allSuspended) {
      dot.className = "status-dot paused";
      $("#daemon-title").textContent = "深度休眠中";
      $("#daemon-desc").textContent = `常驻 ${formatMb(pwsBytes)} · 显存 0.0 MB`;
    } else if (state.diagnostics.manual_paused) {
      dot.className = "status-dot paused";
      $("#daemon-title").textContent = "已手动暂停";
      $("#daemon-desc").textContent = `常驻 ${formatMb(pwsBytes)} · 关窗即退`;
    } else {
      dot.className = "status-dot";
      $("#daemon-title").textContent = "后台守护运行中";
      $("#daemon-desc").textContent = `常驻 ${formatMb(pwsBytes)} · 关窗即退`;
    }
  }

  function renderMonitorStrip() {
    const host = $("#library-monitor-tabs");
    host.innerHTML = "";
    const displays = getDisplays();
    const active = getSelectedDisplay();

    if (displays.length === 0) {
      host.innerHTML = `<span style="font-size:12.5px;color:var(--text-secondary);">启动后台守护后即可按物理屏幕独立分配壁纸</span>`;
      $("#quick-pause-btn").disabled = true;
      return;
    }

    $("#quick-pause-btn").disabled = false;
    $("#quick-pause-btn").textContent = state.diagnostics?.manual_paused ? "恢复播放" : "暂停播放";

    displays.forEach((snap) => {
      const d = snap.display;
      const wpItem = findLocalByPath(snap.desired_wallpaper?.path);
      const chip = document.createElement("button");
      chip.className = `mon-chip${active && d.id === active.display.id ? " active" : ""}`;
      chip.innerHTML = `
        <div class="mon-thumb">${wpItem ? buildLocalMediaPreviewHtml(wpItem) : ""}</div>
        <span class="mon-meta">
          <span class="mon-name">屏幕 #${d.display_index} · ${escapeHtml(d.name)}</span>
          <span class="mon-sub tabular">${d.bounds.width}×${d.bounds.height} · ${getMonitorStatusLabel(snap)}</span>
        </span>
      `;
      chip.addEventListener("click", () => {
        state.selectedDisplayId = d.id;
        syncDraftFromSelectedDisplay();
        renderAll();
      });
      host.appendChild(chip);
    });
  }

  function renderLibraryView() {
    const lib = getLibrary();
    $("#nav-library-count").textContent = String(lib.length);

    const grid = $("#library-grid");
    const empty = $("#library-empty-state");
    const activeDisp = getSelectedDisplay();
    const activePath = activeDisp?.desired_wallpaper?.path || null;

    if (lib.length === 0) {
      grid.innerHTML = "";
      empty.classList.add("visible");
      return;
    }
    empty.classList.remove("visible");

    const q = state.libraryQuery.trim().toLowerCase();
    const items = lib.filter((w) => {
      if (state.libraryFilter !== "all" && w.kind !== state.libraryFilter) return false;
      if (q && !w.title.toLowerCase().includes(q) && !(w.source_name || "").toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });

    if (items.length === 0) {
      grid.innerHTML = `<div style="grid-column:1/-1;padding:42px 0;text-align:center;color:var(--text-secondary);">没有匹配“${escapeHtml(q)}”的本地壁纸</div>`;
      return;
    }

    grid.innerHTML = "";
    items.forEach((wp) => {
      const isApplied = activePath && activePath === wp.path;
      const card = document.createElement("article");
      card.className = `wp-card${isApplied ? " applied" : ""}`;
      card.tabIndex = 0;
      const targetIdx = activeDisp ? activeDisp.display.display_index : 1;
      card.innerHTML = `
        ${buildLocalMediaPreviewHtml(wp)}
        <div class="wp-scrim">
          <div class="wp-top-row">
            <span class="wp-tag">${escapeHtml(wp.resolution || "高清")} · ${wp.kind === "video" ? "动态" : "静态"}</span>
            ${isApplied ? `<span class="wp-active-mark" title="当前屏幕使用中">✓</span>` : ""}
          </div>
          <div class="wp-bottom-row">
            <div class="wp-info">
              <div class="wp-title">${escapeHtml(wp.title)}</div>
              <div class="wp-sub tabular">${escapeHtml(wp.fps_label || "")} · ${formatMb(wp.size_bytes)}</div>
            </div>
            <button class="wp-apply-btn${isApplied ? " always-show subtle-glass" : ""}" data-apply-wp="${escapeHtml(wp.id)}">
              ${isApplied ? "使用中" : `应用到 #${targetIdx}`}
            </button>
          </div>
        </div>
      `;

      card.addEventListener("click", (e) => {
        if (e.target.closest("[data-apply-wp]")) return;
        openDrawer(wp.id);
      });
      card.addEventListener("keydown", (e) => {
        if ((e.key === "Enter" || e.key === " ") && !e.target.closest("button")) {
          e.preventDefault();
          openDrawer(wp.id);
        }
      });

      card.querySelector("[data-apply-wp]").addEventListener("click", (e) => {
        e.stopPropagation();
        if (!activeDisp) {
          showToast("请先启动后台守护进程");
          return;
        }
        applyWallpaperToDisplay(wp.id, activeDisp.display.id, e.currentTarget);
      });

      grid.appendChild(card);
    });
  }

  async function applyWallpaperToDisplay(wpId, displayId, btnEl) {
    if (!state.daemonOnline) {
      showToast("后台守护未运行，请先点击顶部“一键启动后台”");
      return;
    }
    const prevText = btnEl ? btnEl.textContent : "";
    if (btnEl) btnEl.textContent = "切换中...";
    try {
      const res = await invoke("apply_wallpaper", {
        display_id: displayId,
        wallpaper_id: wpId,
        scale_mode: state.draftScale,
        volume_percent: state.draftVolume,
      });
      if (res?.diagnostics) {
        state.diagnostics = res.diagnostics;
        state.daemonOnline = true;
      }
      renderAll();
      if (state.inspectorWpId) renderDrawerContent();
      const wp = findLocalById(wpId);
      showToast(`已应用「${wp ? wp.title : "壁纸"}」`);
    } catch (err) {
      if (btnEl) btnEl.textContent = prevText;
      showToast(`应用壁纸失败：${err.message}`);
    }
  }

  // ==================== Inspector Drawer ====================
  function syncDraftFromSelectedDisplay() {
    const disp = getSelectedDisplay();
    if (!disp || !disp.desired_wallpaper) return;
    state.draftScale = disp.desired_wallpaper.scale_mode || "Fill";
    state.draftVolume =
      disp.desired_wallpaper.kind?.type === "video"
        ? disp.desired_wallpaper.kind.volume_percent || 0
        : 0;
  }

  function renderDrawerContent() {
    const wp = findLocalById(state.inspectorWpId);
    if (!wp) return;
    const activeDisp = getSelectedDisplay();

    $("#drawer-title").textContent = wp.title;
    $("#drawer-preview-box").innerHTML = buildLocalMediaPreviewHtml(wp);
    $("#drawer-res").textContent = wp.resolution || "—";
    $("#drawer-fps").textContent = wp.fps_label || (wp.kind === "video" ? "动态视频" : "静态图片");
    $("#drawer-size").textContent = formatMb(wp.size_bytes);

    const monList = $("#drawer-mon-list");
    monList.innerHTML = "";
    const displays = getDisplays();
    if (displays.length === 0) {
      monList.innerHTML = `<div style="font-size:12.5px;color:var(--text-secondary);">未检测到在线后台守护，请先启动 dozewalld</div>`;
    } else {
      displays.forEach((snap) => {
        const d = snap.display;
        const isCurrent = snap.desired_wallpaper?.path === wp.path;
        const row = document.createElement("div");
        row.className = "drawer-mon-row";
        row.innerHTML = `
          <div>
            <div class="drawer-mon-name">屏幕 #${d.display_index} · ${escapeHtml(d.name)}</div>
            <div class="drawer-mon-res">${d.bounds.width}×${d.bounds.height}${d.is_primary ? " · 主屏" : ""}</div>
          </div>
          ${
            isCurrent
              ? `<span class="inline-pill ok">当前使用中</span>`
              : `<button class="btn btn-primary" style="height:28px;padding:0 11px;font-size:12px;" data-d-apply="${escapeHtml(d.id)}">设为壁纸</button>`
          }
        `;
        const applyBtn = row.querySelector("[data-d-apply]");
        if (applyBtn) {
          applyBtn.addEventListener("click", () => applyWallpaperToDisplay(wp.id, d.id, applyBtn));
        }
        monList.appendChild(row);
      });
    }

    $("#drawer-scope-title").textContent = activeDisp
      ? `当前屏参数（仅作用于屏幕 #${activeDisp.display.display_index} · ${activeDisp.display.name}）`
      : "播放参数";
    $("#drawer-vol-field").style.display = wp.kind === "video" ? "block" : "none";
    $("#drawer-vol-slider").value = String(state.draftVolume);
    $("#drawer-vol-text").textContent =
      state.draftVolume === 0 ? "0%（静音零拷贝）" : `${state.draftVolume}%`;
    $$("#drawer-scale-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", b.dataset.dscale === state.draftScale)
    );
  }

  function openDrawer(wpId) {
    if (!findLocalById(wpId)) return;
    state.inspectorWpId = wpId;
    syncDraftFromSelectedDisplay();
    renderDrawerContent();
    $("#drawer-backdrop").classList.add("open");
    $("#inspector-drawer").classList.add("open");
  }

  function closeDrawer() {
    state.inspectorWpId = null;
    $("#drawer-backdrop").classList.remove("open");
    $("#inspector-drawer").classList.remove("open");
  }

  // ==================== Discover (Dynamic Sources) ====================
  async function loadDiscoverCatalog() {
    state.discoverLoading = true;
    renderDiscoverView();
    try {
      const catalog = await invoke("fetch_discover", {
        source_id: state.discoverSource,
        query: state.discoverQuery.trim() || null,
      });
      state.discoverItems = catalog?.items || [];
      state.discoverSummaries = catalog?.summaries || [];
      state.discoverLoadedOnce = true;
    } catch (err) {
      showToast(`拉取动态壁纸源失败：${err.message}`);
    } finally {
      state.discoverLoading = false;
      renderDiscoverView();
      renderExtensionsView();
    }
  }

  function renderDiscoverView() {
    const sources = state.config?.sources || [];
    const enabledSources = sources.filter((s) => s.enabled);
    $("#nav-sources-count").textContent = `${enabledSources.length} 源`;

    const chips = $("#discover-source-chips");
    chips.innerHTML = "";

    const allChip = document.createElement("button");
    allChip.className = `chip${state.discoverSource === "all" ? " active" : ""}`;
    allChip.textContent = "全部已启用源";
    allChip.addEventListener("click", () => {
      state.discoverSource = "all";
      loadDiscoverCatalog();
    });
    chips.appendChild(allChip);

    enabledSources.forEach((src) => {
      const summary = state.discoverSummaries.find((s) => s.source_id === src.id);
      const isBad = summary?.health?.status === "unreachable";
      const c = document.createElement("button");
      c.className = `chip${state.discoverSource === src.id ? " active" : ""}`;
      c.innerHTML = `${isBad ? `<span class="chip-dot" title="连接异常"></span>` : ""}<span>${escapeHtml(src.name)}</span>`;
      c.addEventListener("click", () => {
        state.discoverSource = src.id;
        loadDiscoverCatalog();
      });
      chips.appendChild(c);
    });

    const unreachableList = state.discoverSummaries.filter((s) => s.health?.status === "unreachable");
    const focusedUnreachable =
      state.discoverSource === "all"
        ? unreachableList[0]
        : unreachableList.find((s) => s.source_id === state.discoverSource);

    const errStrip = $("#source-error-strip");
    if (focusedUnreachable) {
      $("#source-error-text").textContent = `动态源「${focusedUnreachable.source_name}」拉取失败（${focusedUnreachable.health.reason}），本地壁纸与其余源不受影响。`;
      errStrip.classList.add("visible");
    } else {
      errStrip.classList.remove("visible");
    }

    const grid = $("#discover-grid");
    if (state.discoverLoading) {
      grid.innerHTML = `<div style="grid-column:1/-1;padding:48px 0;text-align:center;color:var(--text-secondary);">正在从已启用的动态源拉取高清壁纸清单...</div>`;
      return;
    }

    const filtered = state.discoverItems.filter(
      (item) => state.discoverCat === "all" || item.category === state.discoverCat
    );

    grid.innerHTML = "";
    if (filtered.length === 0) {
      if (!focusedUnreachable) {
        grid.innerHTML = `<div style="grid-column:1/-1;padding:48px 0;text-align:center;color:var(--text-secondary);">当前筛选条件下暂无壁纸，可点右上角「刷新源」或到「壁纸源与扩展」添加自定义 JSON 源。</div>`;
      }
      return;
    }

    const lib = getLibrary();
    filtered.forEach((item) => {
      const localMatch = lib.find((w) => w.remote_item_id === item.id);
      const progress = state.downloadProgress.get(item.id) || 0;
      const isDownloading = progress > 0 && progress < 100;
      const card = document.createElement("article");
      card.className = "wp-card";
      card.innerHTML = `
        <img src="${escapeHtml(item.thumbnail_url)}" alt="${escapeHtml(item.title)}" loading="lazy" />
        <div class="wp-scrim clean-top">
          <div class="wp-bottom-row">
            <div class="wp-info">
              <div class="wp-title">${escapeHtml(item.title)}</div>
              <div class="wp-sub tabular">${escapeHtml(item.resolution)} · ${formatMb(item.size_bytes)} · ${escapeHtml(item.source_name)}</div>
            </div>
            <button class="wp-apply-btn always-show${localMatch ? " subtle-glass" : ""}" data-dl-btn="${escapeHtml(item.id)}">
              ${isDownloading ? `下载 ${progress}%` : localMatch ? "已入库 · 应用" : "下载并应用"}
            </button>
          </div>
        </div>
        ${isDownloading ? `<div class="wp-progress-bar"><div class="wp-progress-fill" style="width:${progress}%"></div></div>` : ""}
      `;

      card.querySelector("[data-dl-btn]").addEventListener("click", (e) => {
        e.stopPropagation();
        if (localMatch) {
          const disp = getSelectedDisplay();
          if (disp) {
            applyWallpaperToDisplay(localMatch.id, disp.display.id, e.currentTarget);
          } else {
            showToast("该壁纸已入库，启动后台后即可一键应用");
          }
          return;
        }
        startRemoteDownload(item);
      });
      grid.appendChild(card);
    });
  }

  async function startRemoteDownload(item) {
    if (state.downloadProgress.has(item.id)) return;
    state.downloadProgress.set(item.id, 5);
    renderDiscoverView();
    const disp = getSelectedDisplay();
    try {
      const res = await invoke("download_and_apply", {
        item,
        display_id: disp ? disp.display.id : null,
        scale_mode: state.draftScale,
      });
      if (res?.config) state.config = res.config;
      if (typeof res?.wallpapers_bytes === "number") state.wallpapersBytes = res.wallpapers_bytes;
      if (typeof res?.cache_bytes === "number") state.cacheBytes = res.cache_bytes;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      showToast(`已下载入库${disp ? "并应用" : ""}「${item.title}」`);
    } catch (err) {
      showToast(`下载失败：${err.message}`);
    } finally {
      state.downloadProgress.delete(item.id);
      renderAll();
    }
  }

  // ==================== Displays View ====================
  function renderDisplaysView() {
    const stage = $("#topology-stage");
    stage.innerHTML = "";
    const displays = getDisplays();
    const active = getSelectedDisplay();

    if (displays.length === 0) {
      stage.innerHTML = `<div style="padding:18px 0;color:var(--text-secondary);">未检测到已连接的后台守护，请先点击顶部「一键启动后台」。</div>`;
      $("#selected-display-heading").textContent = "未连接显示器";
      $("#disp-hw-id").textContent = "启动后台后将自动读取每块显示器的物理硬件身份";
      $("#disp-state-pill").textContent = "未连接";
      $("#disp-state-pill").className = "inline-pill";
      return;
    }

    displays.forEach((snap) => {
      const d = snap.display;
      const wpItem = findLocalByPath(snap.desired_wallpaper?.path);
      const ratio = d.bounds.width > 0 && d.bounds.height > 0 ? d.bounds.width / d.bounds.height : 16 / 9;
      const wPx = d.is_primary ? 228 : 204;
      const hPx = Math.round(wPx / ratio);
      const el = document.createElement("div");
      el.className = `topo-screen${active && d.id === active.display.id ? " active" : ""}`;
      el.innerHTML = `
        <div class="topo-monitor-unit">
          <div class="topo-bezel" style="width:${wPx}px;height:${hPx}px;">
            ${wpItem ? buildLocalMediaPreviewHtml(wpItem) : ""}
            <span class="topo-badge">屏幕 #${d.display_index}${d.is_primary ? " · 主屏" : ""}</span>
          </div>
          <div class="topo-stand-neck"></div>
          <div class="topo-stand-foot"></div>
        </div>
        <div class="topo-label">${escapeHtml(d.name)}</div>
        <div class="topo-res">${d.bounds.width}×${d.bounds.height} · ${getMonitorStatusLabel(snap)}</div>
      `;
      el.addEventListener("click", () => {
        state.selectedDisplayId = d.id;
        syncDraftFromSelectedDisplay();
        renderAll();
      });
      stage.appendChild(el);
    });

    if (!active) return;
    const d = active.display;
    const statusText = getMonitorStatusLabel(active);
    $("#selected-display-heading").textContent = `当前选中：屏幕 #${d.display_index} · ${d.name}（${d.bounds.width}×${d.bounds.height}）`;
    $("#disp-hw-id").textContent = `${d.identity_reliable ? "物理硬件稳定绑定" : "降级显示标识"} · ${d.id}`;

    const pill = $("#disp-state-pill");
    pill.textContent = `${statusText} · 已绑定`;
    pill.className = `inline-pill ${statusText === "深度休眠" || statusText.includes("暂停") ? "warn" : "ok"}`;

    const currentScale = active.desired_wallpaper?.scale_mode || state.draftScale;
    $$("#disp-scale-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", b.dataset.scale === currentScale)
    );

    const isVideo = active.desired_wallpaper?.kind?.type === "video";
    const vol = isVideo ? active.desired_wallpaper.kind.volume_percent || 0 : 0;
    $("#disp-volume-slider").disabled = !isVideo;
    $("#disp-volume-slider").value = String(vol);
    $("#disp-volume-val").textContent = isVideo ? `${vol}%` : "—";
    $("#disp-volume-hint").textContent = !isVideo
      ? "当前屏幕未播放视频壁纸，无需音频输出"
      : vol === 0
      ? "静音模式下自动启用低占用零拷贝直出引擎"
      : `当前音量 ${vol}%，自动切换为音画同步引擎`;
  }

  // ==================== Power & Live Health View ====================
  function renderPowerView() {
    const diag = state.diagnostics;
    const policy = state.config?.power_policy || {
      pause_when_occluded: true,
      release_vram_on_fullscreen_game: true,
      pause_on_battery_saver: true,
    };

    $("#policy-occluded").checked = Boolean(policy.pause_when_occluded);
    $("#policy-game").checked = Boolean(policy.release_vram_on_fullscreen_game);
    $("#policy-battery").checked = Boolean(policy.pause_on_battery_saver);

    if (!state.daemonOnline || !diag) {
      $("#m-daemon-ram").textContent = "0.0 MB";
      $("#m-worker-ram").textContent = "0.0 MB";
      $("#m-local-vram").textContent = "0.0 MB";
      $("#m-shared-vram").textContent = "0.0 MB";
      $("#m-daemon-note").textContent = "后台守护未运行";
      $("#m-worker-note").textContent = "未运行";
      renderDiagnosticsLogList();
      return;
    }

    const daemonBytes = diag.daemon_private_working_set_bytes ?? diag.daemon_working_set_bytes;
    $("#m-daemon-ram").textContent = formatMb(daemonBytes);
    $("#m-daemon-note").textContent = diag.desktop_mode_label || "常驻零 3D 驱动";

    const vms = diag.video_metrics || [];
    if (vms.length === 0) {
      $("#m-worker-ram").textContent = "0.0 MB";
      $("#m-worker-ram").className = "health-value good";
      $("#m-worker-note").textContent = "无活跃解码子进程";
      $("#m-local-vram").textContent = "0.0 MB";
      $("#m-local-vram").className = "health-value good";
      $("#m-shared-vram").textContent = "0.0 MB";
      $("#m-shared-vram").className = "health-value good";
      $("#m-gpu-note").textContent = "显存已完全归还系统";
    } else {
      const workerRam = vms.reduce(
        (acc, m) => acc + (m.worker_private_working_set_bytes ?? m.worker_working_set_bytes ?? 0),
        0
      );
      const localVram = vms.reduce((acc, m) => acc + (m.gpu_local_usage_bytes ?? 0), 0);
      const sharedVram = vms.reduce((acc, m) => acc + (m.gpu_non_local_usage_bytes ?? 0), 0);
      const first = vms[0];
      $("#m-worker-ram").textContent = formatMb(workerRam);
      $("#m-worker-ram").className = "health-value";
      $("#m-worker-note").textContent = first.worker_pid
        ? `PID ${first.worker_pid} · ${vms.length} 路硬解`
        : `${vms.length} 路硬解中`;
      $("#m-local-vram").textContent = formatMb(localVram);
      $("#m-local-vram").className = "health-value";
      $("#m-shared-vram").textContent = formatMb(sharedVram);
      $("#m-shared-vram").className = "health-value";
      $("#m-gpu-note").textContent = first.gpu_name || first.engine_label;
    }

    renderDiagnosticsLogList();
  }

  function parseLogLine(rawLine) {
    const m = rawLine.match(/^\[([^\]]+)\]\s+\[(INFO|WARN|ERROR|FATAL)\]\s+\[([^\]]+)\]\s+(.*)$/);
    if (!m) {
      return { ts: "", level: "INFO", comp: "", msg: rawLine };
    }
    return { ts: m[1], level: m[2], comp: m[3], msg: m[4] };
  }

  function formatLogBytes(bytes) {
    if (!bytes || bytes <= 0) return "0 KB";
    if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }

  function renderDiagnosticsLogList() {
    const metaEl = $("#diag-logs-meta");
    if (metaEl) {
      const total = state.logLines.length;
      metaEl.textContent = state.logsLoadedOnce
        ? `持久化滚动日志（自动脱敏 · 最多保留 4 MB）· 已加载 ${total} 条 · 占用 ${formatLogBytes(state.logsBytes)}`
        : "正在读取本地持久化日志...";
    }

    $$("#diag-log-filter-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", b.dataset.logFilter === state.logFilter)
    );

    const listEl = $("#sleep-log-list");
    if (!listEl) return;

    const parsed = state.logLines.map(parseLogLine);
    const filtered = parsed.filter((item) => {
      if (state.logFilter === "issues") {
        return item.level === "WARN" || item.level === "ERROR" || item.level === "FATAL";
      }
      if (state.logFilter === "daemon") return item.comp === "dozewalld";
      if (state.logFilter === "ui") return item.comp === "dozewall-ui";
      return true;
    });

    if (filtered.length === 0) {
      const emptyHint =
        state.logFilter === "issues"
          ? "当前日志中没有告警或错误记录。"
          : state.logsLoadedOnce
          ? "暂无持久化运行日志；软件启停、切壁纸、同步与异常记录会自动写入本地滚动日志。"
          : "正在读取本地持久化日志...";
      listEl.innerHTML = `<div class="log-empty">${escapeHtml(emptyHint)}</div>`;
      return;
    }

    listEl.innerHTML = filtered
      .map((item) => {
        const cls = item.level.toLowerCase();
        const shortTs = item.ts.length > 19 ? item.ts : item.ts.replace(/^\d{4}-/, "");
        return `
          <div class="log-line">
            ${shortTs ? `<span class="log-ts">${escapeHtml(shortTs)}</span>` : ""}
            <span class="log-badge ${escapeHtml(cls)}">${escapeHtml(item.level)}</span>
            ${item.comp ? `<span class="log-comp">${escapeHtml(item.comp)}</span>` : ""}
            <span class="log-msg">${escapeHtml(item.msg)}</span>
          </div>`;
      })
      .join("");
  }

  async function loadDiagnosticsBundle() {
    try {
      const res = await invoke("get_diagnostics_bundle");
      state.logLines = Array.isArray(res?.log_lines) ? res.log_lines : [];
      state.logReportText = res?.report_text || "";
      state.logsDirDisplay = res?.logs_dir_display || "";
      state.logsBytes = Number(res?.logs_bytes || 0);
      state.logsLoadedOnce = true;
      if (res?.diagnostics) {
        state.diagnostics = res.diagnostics;
        state.daemonOnline = true;
      }
      if (state.activeView === "power") {
        renderDiagnosticsLogList();
      }
      return res;
    } catch (err) {
      state.logsLoadedOnce = true;
      if (state.activeView === "power") {
        renderDiagnosticsLogList();
      }
      return null;
    }
  }

  async function copyTextToClipboard(text) {
    if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch (_) {}
    }
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.style.position = "fixed";
    ta.style.opacity = "0";
    ta.style.left = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch (_) {
      ok = false;
    }
    document.body.removeChild(ta);
    return ok;
  }

  // ==================== Extensions & Dynamic Sources ====================
  function renderExtensionsView() {
    const sources = state.config?.sources || [];
    const srcList = $("#source-registry-list");
    srcList.innerHTML = "";

    sources.forEach((src) => {
      const summary = state.discoverSummaries.find((s) => s.source_id === src.id);
      const isBad = summary?.health?.status === "unreachable";
      const itemCount =
        summary?.health?.status === "healthy" ? summary.health.item_count : null;
      const kindLabel =
        src.kind === "bing_uhd"
          ? "必应官方 4K"
          : src.kind === "wallhaven"
          ? "公开适配器"
          : "JSON 清单";

      const row = document.createElement("div");
      row.className = "plate-row";
      row.innerHTML = `
        <div class="row-text">
          <div class="row-title">
            <span>${escapeHtml(src.name)}</span>
            <span class="inline-pill">${kindLabel}</span>
            ${isBad ? `<span class="inline-pill err">连接异常</span>` : ""}
          </div>
          <div class="row-desc tabular">${escapeHtml(src.url)}${
        isBad
          ? ` · ${escapeHtml(summary.health.reason)}`
          : itemCount != null
          ? ` · ${itemCount} 份可用`
          : ""
      }</div>
        </div>
        <div style="display:flex;align-items:center;gap:14px;">
          ${isBad ? `<button class="btn btn-soft" data-retry-src="${escapeHtml(src.id)}" style="height:28px;padding:0 10px;font-size:12px;">重试</button>` : ""}
          ${!src.builtin ? `<button class="btn btn-ghost" data-del-src="${escapeHtml(src.id)}" style="height:28px;padding:0 8px;color:var(--red);">移除</button>` : ""}
          <label class="switch">
            <input type="checkbox" ${src.enabled ? "checked" : ""} data-toggle-src="${escapeHtml(src.id)}" />
            <span class="slider"></span>
          </label>
        </div>
      `;

      row.querySelector("[data-toggle-src]").addEventListener("change", async (e) => {
        try {
          const res = await invoke("toggle_source", { id: src.id, enabled: e.target.checked });
          if (res?.config) state.config = res.config;
          state.discoverLoadedOnce = false;
          renderDiscoverView();
          showToast(`${src.name} 已${e.target.checked ? "启用" : "停用"}`);
        } catch (err) {
          showToast(`更新源开关失败：${err.message}`);
        }
      });

      const retryBtn = row.querySelector("[data-retry-src]");
      if (retryBtn) {
        retryBtn.addEventListener("click", () => {
          state.discoverSource = src.id;
          loadDiscoverCatalog();
          showToast(`正在重试连接「${src.name}」...`);
        });
      }

      const delBtn = row.querySelector("[data-del-src]");
      if (delBtn) {
        delBtn.addEventListener("click", async () => {
          try {
            const res = await invoke("remove_source", { id: src.id });
            if (res?.config) state.config = res.config;
            if (state.discoverSource === src.id) state.discoverSource = "all";
            state.discoverLoadedOnce = false;
            renderAll();
            showToast(`已移除动态源「${src.name}」`);
          } catch (err) {
            showToast(`移除源失败：${err.message}`);
          }
        });
      }

      srcList.appendChild(row);
    });

    const ext = state.config?.extensions || {};
    $("#nav-ext-playlist").style.display = ext.playlist_enabled ? "flex" : "none";
    $("#nav-ext-daynight").style.display = ext.daynight_enabled ? "flex" : "none";
    $("#nav-ext-hotkeys").style.display = ext.hotkeys_enabled ? "flex" : "none";
    $("#nav-ext-sync").style.display = ext.sync_enabled ? "flex" : "none";
    if (!ext.playlist_enabled && state.activeView === "ext-playlist") {
      switchView("extensions");
    }
    if (!ext.daynight_enabled && state.activeView === "ext-daynight") {
      switchView("extensions");
    }
    if (!ext.hotkeys_enabled && state.activeView === "ext-hotkeys") {
      switchView("extensions");
    }
    if (!ext.sync_enabled && state.activeView === "ext-sync") {
      switchView("extensions");
    }
    $("#playlist-shuffle-toggle").checked = Boolean(ext.playlist_shuffle);
    $$("#playlist-interval-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", Number(b.dataset.iv) === (ext.playlist_interval_minutes || 30))
    );

    const modules = [
      {
        key: "playlist_enabled",
        name: "定时轮播换壁纸",
        desc: "按 15 分钟、1 小时或每天自动切换本地库壁纸，开启后侧栏出现专属入口（桌面休眠期间自动跳过）",
        ready: true,
      },
      {
        key: "daynight_enabled",
        name: "日夜 / 深浅色自动切换壁纸",
        desc: "跟随系统深浅色外观或按本地时间段自动切换日间与夜间壁纸（纯本地零联网、免定位）",
        ready: true,
      },
      {
        key: "hotkeys_enabled",
        name: "全局快捷键控制",
        desc: "系统内核托管热键（默认关闭、免隐私权限、零键盘钩子），一键暂停、切下一张壁纸或隐藏桌面图标",
        ready: true,
      },
      {
        key: "sync_enabled",
        name: "多设备云端同步（WebDAV）",
        desc: "连接坚果云、Alist、Nextcloud 或自建 NAS，增量同步配置、动态源与壁纸文件（密码仅存系统凭据库）",
        ready: true,
      },
    ];

    const extList = $("#extension-modules-list");
    extList.innerHTML = "";
    modules.forEach((m) => {
      const row = document.createElement("div");
      row.className = "plate-row";
      row.innerHTML = `
        <div class="row-text">
          <div class="row-title">
            <span>${m.name}</span>
          </div>
          <div class="row-desc">${m.desc}</div>
        </div>
        <label class="switch">
          <input type="checkbox" ${ext[m.key] ? "checked" : ""} data-ext-key="${m.key}" />
          <span class="slider"></span>
        </label>
      `;
      const input = row.querySelector("[data-ext-key]");
      input.addEventListener("change", async (e) => {
        const nextExt = { ...state.config.extensions, [m.key]: e.target.checked };
        try {
          const res = await invoke("update_extensions", nextExt);
          if (res?.config) state.config = res.config;
          if (res?.diagnostics) state.diagnostics = res.diagnostics;
          renderExtensionsView();
          showToast(`扩展「${m.name}」已${e.target.checked ? "启用并挂载" : "停用并卸载"}`);
        } catch (err) {
          e.target.checked = !e.target.checked;
          showToast(`更新扩展失败：${err.message}`);
        }
      });
      extList.appendChild(row);
    });

    renderPlaylistView();
    renderDayNightView();
    renderHotkeysView();
  }

  function renderPlaylistView() {
    if (!state.config) return;
    const ext = state.config.extensions || {};
    const lib = getLibrary();
    const scope = ext.playlist_scope === "selected_only" ? "selected_only" : "all_library";
    const selectedSet = new Set(ext.playlist_wallpaper_ids || []);
    const validSelectedCount = lib.filter((w) => selectedSet.has(w.id)).length;

    $("#ext-playlist-count").textContent = String(
      scope === "selected_only" ? validSelectedCount : lib.length
    );
    $$("#playlist-scope-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", b.dataset.plScope === scope)
    );

    const pickerSec = $("#playlist-picker-section");
    if (!pickerSec) return;
    pickerSec.style.display = scope === "selected_only" ? "block" : "none";
    if (scope !== "selected_only") return;

    $("#playlist-selected-summary").textContent = `已选 ${validSelectedCount} / ${lib.length} 份壁纸`;
    const hint = $("#playlist-min-hint");
    if (hint) hint.style.display = validSelectedCount < 2 ? "inline-flex" : "none";

    const grid = $("#playlist-pick-grid");
    if (!grid) return;
    if (lib.length === 0) {
      grid.innerHTML = `<div style="grid-column:1/-1;padding:28px 0;text-align:center;color:var(--text-secondary);font-size:13px;">本地壁纸库为空，请先在「我的壁纸」导入或从「发现壁纸」下载壁纸。</div>`;
      return;
    }

    grid.innerHTML = "";
    lib.forEach((wp) => {
      const checked = selectedSet.has(wp.id);
      const card = document.createElement("button");
      card.type = "button";
      card.className = `playlist-pick-card${checked ? " selected" : ""}`;
      card.setAttribute("aria-pressed", checked ? "true" : "false");
      card.innerHTML = `
        <div class="playlist-pick-thumb">${buildLocalMediaPreviewHtml(wp)}</div>
        <span class="playlist-pick-check" aria-hidden="true">✓</span>
        <div class="playlist-pick-meta">
          <span class="playlist-pick-title">${escapeHtml(wp.title)}</span>
          <span class="playlist-pick-kind">${wp.kind === "video" ? "动态" : "静态"}</span>
        </div>
      `;
      card.addEventListener("click", () => {
        const curIds = new Set(state.config?.extensions?.playlist_wallpaper_ids || []);
        if (curIds.has(wp.id)) {
          curIds.delete(wp.id);
        } else {
          curIds.add(wp.id);
        }
        // 只保留本地库中真实存在的 ID，保持顺序整洁
        const ordered = lib.filter((w) => curIds.has(w.id)).map((w) => w.id);
        saveExtensionsPatch(
          { playlist_wallpaper_ids: ordered },
          curIds.has(wp.id) ? `已将「${wp.title}」加入轮播清单` : `已将「${wp.title}」移出轮播清单`
        );
      });
      grid.appendChild(card);
    });
  }

  function minutesToTimeStr(totalMinutes) {
    const clamped = ((Number(totalMinutes) || 0) % 1440 + 1440) % 1440;
    const hh = String(Math.floor(clamped / 60)).padStart(2, "0");
    const mm = String(clamped % 60).padStart(2, "0");
    return `${hh}:${mm}`;
  }

  function timeStrToMinutes(raw, fallback) {
    const m = /^(\d{1,2}):(\d{2})$/.exec((raw || "").trim());
    if (!m) return fallback;
    const h = Number(m[1]);
    const min = Number(m[2]);
    if (h < 0 || h > 23 || min < 0 || min > 59) return fallback;
    return h * 60 + min;
  }

  function hydrateDayNightTimeInputs() {
    const ext = state.config?.extensions || {};
    const dayInput = $("#daynight-day-time");
    const nightInput = $("#daynight-night-time");
    if (dayInput) dayInput.value = minutesToTimeStr(ext.daynight_day_start_minutes ?? 420);
    if (nightInput) nightInput.value = minutesToTimeStr(ext.daynight_night_start_minutes ?? 1140);
  }

  function populateDayNightSelect(selectEl, selectedId, previewEl, kindPillEl) {
    if (!selectEl) return;
    const lib = getLibrary();
    const desiredVal = selectedId || "";
    const sig = lib.map((w) => `${w.id}:${w.title}`).join("|");
    if (selectEl.dataset.libSig !== sig) {
      selectEl.innerHTML =
        `<option value="">— 暂不指定（保持当前壁纸）—</option>` +
        lib
          .map(
            (w) =>
              `<option value="${escapeHtml(w.id)}">${escapeHtml(w.title)} (${
                w.kind === "video" ? "动态视频" : "静态图片"
              })</option>`
          )
          .join("");
      selectEl.dataset.libSig = sig;
    }
    selectEl.value = lib.some((w) => w.id === desiredVal) ? desiredVal : "";

    const matched = lib.find((w) => w.id === selectEl.value) || null;
    if (kindPillEl) {
      kindPillEl.textContent = matched
        ? matched.kind === "video"
          ? "动态视频"
          : "静态图片"
        : "未指定";
      kindPillEl.className = `inline-pill${matched ? " ok" : ""}`;
    }
    if (previewEl) {
      previewEl.innerHTML = matched
        ? buildLocalMediaPreviewHtml(matched)
        : `<span>${lib.length === 0 ? "本地壁纸库为空，请先导入或下载壁纸" : "请从下方挑选一份本地壁纸"}</span>`;
    }
  }

  function renderDayNightView() {
    if (!state.config) return;
    const ext = state.config.extensions || {};
    const mode = ext.daynight_mode === "schedule" ? "schedule" : "system_theme";
    $$("#daynight-mode-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", b.dataset.dnMode === mode)
    );
    const schedRow = $("#daynight-schedule-row");
    if (schedRow) {
      schedRow.style.display = mode === "schedule" ? "flex" : "none";
    }
    const pill = $("#daynight-status-pill");
    if (pill) {
      if (mode === "system_theme") {
        if (typeof state.diagnostics?.system_dark_mode === "boolean") {
          pill.textContent = state.diagnostics.system_dark_mode
            ? "当前系统：深色外观"
            : "当前系统：浅色外观";
        } else {
          pill.textContent = "跟随系统深浅色";
        }
      } else {
        pill.textContent = `日间 ${minutesToTimeStr(
          ext.daynight_day_start_minutes ?? 420
        )} · 夜间 ${minutesToTimeStr(ext.daynight_night_start_minutes ?? 1140)}`;
      }
    }
    populateDayNightSelect(
      $("#daynight-day-select"),
      ext.daynight_day_wallpaper_id,
      $("#daynight-day-preview"),
      $("#daynight-day-kind-pill")
    );
    populateDayNightSelect(
      $("#daynight-night-select"),
      ext.daynight_night_wallpaper_id,
      $("#daynight-night-preview"),
      $("#daynight-night-kind-pill")
    );
  }

  function formatHotkeyDisplay(canonical) {
    const raw = (canonical || "").trim();
    if (!raw) return "未设置";
    const isMac = state.platform === "macos";
    return raw
      .split("+")
      .map((part) => {
        const u = part.trim().toUpperCase();
        if (u === "CTRL") return isMac ? "⌃ Control" : "Ctrl";
        if (u === "ALT") return isMac ? "⌥ Option" : "Alt";
        if (u === "SHIFT") return isMac ? "⇧ Shift" : "Shift";
        if (u === "META") return isMac ? "⌘ Cmd" : "Win";
        if (u === "SPACE") return "Space";
        return part.trim();
      })
      .join(" + ");
  }

  function renderHotkeysView() {
    if (!state.config) return;
    const ext = state.config.extensions || {};
    const isMac = state.platform === "macos";
    const iconsRow = $("#hk-row-icons");
    if (iconsRow) iconsRow.style.display = isMac ? "none" : "flex";

    const bindings = [
      ["hotkey_toggle_pause", "#hk-btn-pause", "#hk-en-pause", "Ctrl+Alt+Shift+P"],
      ["hotkey_next_wallpaper", "#hk-btn-next", "#hk-en-next", "Ctrl+Alt+Shift+N"],
      ["hotkey_toggle_icons", "#hk-btn-icons", "#hk-en-icons", "Ctrl+Alt+Shift+D"],
    ];
    bindings.forEach(([field, btnSel, enSel, fallback]) => {
      const b = ext[field] || { enabled: true, shortcut: fallback };
      const btn = $(btnSel);
      const chk = $(enSel);
      if (btn) {
        const isRec = state.recordingHotkeyField === field;
        btn.classList.toggle("recording", isRec);
        btn.textContent = isRec ? "按下新组合键（Esc 取消）..." : formatHotkeyDisplay(b.shortcut || fallback);
      }
      if (chk) chk.checked = Boolean(b.enabled);
    });

    const errors = state.diagnostics?.hotkey_errors || [];
    const fb = $("#hotkeys-feedback-banner");
    if (errors.length > 0) {
      renderFeedbackBanner(fb, {
        tone: "err",
        message: `以下快捷键注册冲突或无效：${errors.join("；")}`,
      });
    } else if (state.daemonOnline && ext.hotkeys_enabled) {
      renderFeedbackBanner(fb, {
        tone: "ok",
        message: "已启用的系统托管快捷键全部生效（零全局键盘钩子，不记录按键、无隐私权限弹窗）。",
      });
    } else {
      renderFeedbackBanner(fb, null);
    }
  }

  function renderGeneralView() {
    if (!state.config) return;
    $("#app-version").textContent = `v${state.version}`;
    $("#autostart-toggle").checked = Boolean(state.config.autostart_enabled);
    $("#tray-icon-toggle").checked = state.config.ui?.show_tray_icon !== false;
    $("#shutdown-daemon-btn").disabled = !state.daemonOnline;
    const trayDesc = $("#tray-icon-desc");
    if (trayDesc) {
      if (state.daemonOnline && state.diagnostics?.tray_status_note) {
        trayDesc.textContent = state.diagnostics.tray_status_note;
      } else {
        trayDesc.textContent =
          state.platform === "macos"
            ? "点击顶部菜单栏图标可快速暂停、查看资源占用、打开本界面或退出恢复原桌面"
            : "右键托盘可快速暂停、查看资源占用、打开本界面或退出恢复原桌面";
      }
    }
    const winCompatSection = $("#windows-wallpaper-compat-section");
    if (winCompatSection) {
      const showWinCompat = state.platform !== "macos";
      winCompatSection.style.display = showWinCompat ? "block" : "none";
      if (showWinCompat) {
        $("#sync-static-sys-wp-toggle").checked = Boolean(
          state.config.sync_static_to_system_wallpaper
        );
      }
    }
    const winIconsSection = $("#windows-desktop-icons-section");
    if (winIconsSection) {
      const showWinIcons = state.platform !== "macos";
      winIconsSection.style.display = showWinIcons ? "block" : "none";
      if (showWinIcons) {
        const iconPrefs = state.config.desktop_icons || {};
        const liveHidden =
          typeof state.diagnostics?.desktop_icons_hidden === "boolean"
            ? state.diagnostics.desktop_icons_hidden
            : Boolean(iconPrefs.hide_desktop_icons);
        $("#hide-desktop-icons-toggle").checked = liveHidden;
        $("#dblclick-desktop-icons-toggle").checked = Boolean(iconPrefs.double_click_toggle);
        $("#restore-icons-on-exit-toggle").checked = iconPrefs.restore_on_exit !== false;
      }
    }
    $("#wallpapers-dir-desc").textContent = `${state.wallpapersDirDisplay} · 已用 ${formatMb(state.wallpapersBytes)}`;
    $("#wp-dir-mode-pill").textContent = state.isCustomWallpapersDir ? "已自定义" : "默认位置";
    $("#wp-dir-mode-pill").className = `inline-pill${state.isCustomWallpapersDir ? " ok" : ""}`;
    $("#reset-wp-dir-btn").style.display = state.isCustomWallpapersDir ? "inline-flex" : "none";
    const syncInfo = state.config.sync || {};
    const syncConfigured = isWebDavConfigured();
    $("#general-sync-desc").textContent = syncInfo.last_sync_summary
      ? `上次同步：${syncInfo.last_sync_summary}`
      : syncConfigured
      ? `已配置 ${maskWebDavSummary(syncInfo.endpoint_url, syncInfo.username)}`
      : "支持坚果云、Alist、Nextcloud 与自建 NAS，在多台电脑间同步设置和壁纸";
    const quickSyncBtn = $("#general-quick-sync-btn");
    if (quickSyncBtn) {
      quickSyncBtn.style.display = syncConfigured && state.hasSyncPassword ? "inline-flex" : "none";
      quickSyncBtn.disabled = state.syncRunning || state.syncTesting;
      quickSyncBtn.textContent = state.syncRunning ? "同步中..." : "立即同步";
    }
    $("#jump-open-sync-btn").textContent = syncConfigured ? "同步设置" : "配置同步";
    $("#cache-desc").textContent = `${state.cacheDirDisplay} · 已用 ${formatMb(state.cacheBytes)}`;
    const uninstallDesc = $("#uninstall-row-desc");
    if (uninstallDesc) {
      if (state.uninstallMode === "macos_app_bundle") {
        uninstallDesc.textContent =
          "优雅恢复原桌面、移除开机自启项与钥匙串凭据，并将 DozeWall.app 移入废纸篓";
      } else if (state.uninstallMode === "windows_installer") {
        uninstallDesc.textContent =
          "拉起 Windows 标准卸载向导，自动恢复原桌面与桌面图标并可选择清理缓存数据";
      } else {
        uninstallDesc.textContent =
          "停止后台守护、移除开机自启与凭据并打开程序所在目录，方便直接删除便携文件夹";
      }
    }
    applyThemeVisual(state.config.ui?.theme, state.config.ui?.accent);
    renderUpdateSection();
    renderSyncView();
  }

  function formatUnixTime(secs) {
    if (!secs) return "";
    const d = new Date(secs * 1000);
    const pad = (n) => String(n).padStart(2, "0");
    return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
  }

  function isWebDavConfigured() {
    const sync = state.config?.sync || {};
    return Boolean((sync.endpoint_url || "").trim() && (sync.username || "").trim());
  }

  function isWebDavReadyForAutoSync() {
    return Boolean(
      state.config?.extensions?.sync_enabled && isWebDavConfigured() && state.hasSyncPassword
    );
  }

  function maskUsername(rawUser) {
    const u = (rawUser || "").trim();
    if (!u) return "";
    const at = u.indexOf("@");
    if (at > 0) {
      const local = u.slice(0, at);
      const domain = u.slice(at);
      const visible = local.length <= 2 ? local.slice(0, 1) : local.slice(0, 2);
      return `${visible}***${domain}`;
    }
    const visible = u.length <= 2 ? u.slice(0, 1) : u.slice(0, 2);
    return `${visible}***`;
  }

  function maskWebDavSummary(endpointUrl, username) {
    let host = "WebDAV 服务器";
    try {
      const parsed = new URL(endpointUrl);
      if (parsed.host) host = parsed.host;
    } catch {
      // 地址不完整时仅显示通用称呼，不暴露原始文本
    }
    const maskedUser = maskUsername(username);
    return maskedUser
      ? `${host} · ${maskedUser} · 同步路径与密码已隐藏`
      : `${host} · 同步路径与密码已隐藏`;
  }

  function renderFeedbackBanner(el, fb) {
    if (!el) return;
    if (fb && fb.message) {
      const tone = fb.tone || "info";
      el.className = `sync-feedback-banner visible ${tone}`;
      el.textContent = fb.message;
    } else {
      el.className = "sync-feedback-banner";
      el.textContent = "";
    }
  }

  function hydrateSyncFormInputs() {
    if (!state.config) return;
    const sync = state.config.sync || {};
    $("#sync-endpoint-input").value = sync.endpoint_url || "";
    $("#sync-user-input").value = sync.username || "";
  }

  function hydrateUpdateManifestInput() {
    if (!state.config) return;
    const upd = state.config.updates || {};
    $("#update-manifest-input").value = upd.manifest_url || state.defaultManifestUrl || "";
  }

  function renderSyncView() {
    if (!state.config) return;
    const sync = state.config.sync || {};
    const configured = isWebDavConfigured();
    if (state.syncFormExpanded === null) {
      state.syncFormExpanded = !configured;
    }

    $("#sync-cred-pill").style.display = configured && state.hasSyncPassword ? "inline-flex" : "none";
    $("#sync-auto-pill").style.display = state.syncPendingAutoPush && !state.syncRunning ? "inline-flex" : "none";
    $("#sync-saved-pill").style.display = configured ? "inline-flex" : "none";
    $("#sync-saved-pill").textContent = state.hasSyncPassword
      ? "已保存 · 密码已加密"
      : "已保存 · 待填密码";
    $("#sync-unconfigured-pill").style.display = configured ? "none" : "inline-flex";
    $("#sync-clear-pwd-btn").style.display = state.hasSyncPassword ? "inline-flex" : "none";
    const credVaultName = state.platform === "macos" ? "macOS 钥匙串" : "系统凭据管理器";
    $("#sync-pass-hint").textContent = state.hasSyncPassword
      ? `已安全保存在${credVaultName}（留空不改密码）`
      : "仅存系统凭据库，绝不写配置文件";

    $("#sync-server-summary").textContent = configured
      ? maskWebDavSummary(sync.endpoint_url, sync.username)
      : "填写坚果云、Alist、Nextcloud 或 NAS 的 WebDAV 地址与账号，保存后将自动折叠隐藏";
    $("#sync-form-body").classList.toggle("collapsed", !state.syncFormExpanded);
    $("#sync-toggle-form-btn").textContent = state.syncFormExpanded ? "收起" : "展开修改";

    $("#sync-opt-auto-open").checked = sync.auto_sync_on_open !== false;
    $("#sync-opt-auto-push").checked = sync.auto_push_on_change !== false;
    $("#sync-opt-settings").checked = sync.sync_settings !== false;
    $("#sync-opt-sources").checked = sync.sync_sources !== false;
    $("#sync-opt-wallpapers").checked = sync.sync_wallpapers !== false;
    $("#sync-opt-auto-apply").checked = Boolean(sync.auto_apply_primary_wallpaper);
    const maxMb = Number(sync.max_file_size_mb ?? 50);
    $$("#sync-max-mb-seg .seg-btn").forEach((b) =>
      b.classList.toggle("active", Number(b.dataset.maxmb) === maxMb)
    );

    if (sync.last_sync_unix_secs > 0) {
      $("#sync-status-title").textContent = `上次同步：${formatUnixTime(sync.last_sync_unix_secs)}`;
      $("#sync-status-desc").textContent = sync.last_sync_summary || "同步完成";
    } else if (configured) {
      $("#sync-status-title").textContent = "已就绪，可随时手动上传、下载或双向同步";
      $("#sync-status-desc").textContent =
        "服务器信息已折叠隐藏；点击下方按钮即可手动同步，或开启按需自动同步";
    } else {
      $("#sync-status-title").textContent = "尚未配置 WebDAV 服务器";
      $("#sync-status-desc").textContent =
        "在下方填写坚果云、Alist、Nextcloud 或 NAS 地址并保存后，即可一键上传、下载或双向同步";
    }

    renderFeedbackBanner($("#sync-feedback-banner"), state.syncFeedback);
    renderFeedbackBanner($("#sync-server-feedback"), state.syncServerFeedback);

    const busy = state.syncRunning || state.syncTesting;
    $("#sync-bidirectional-btn").disabled = busy;
    $("#sync-push-btn").disabled = busy;
    $("#sync-pull-btn").disabled = busy;
    $("#sync-test-btn").disabled = busy;
    $("#sync-save-btn").disabled = busy;
    $("#sync-bidirectional-label").textContent =
      state.syncRunning && (state.syncActiveMode === "bidirectional" || state.syncActiveMode === "auto_push")
        ? "双向同步中..."
        : "立即双向同步";
    $("#sync-push-label").textContent =
      state.syncRunning && state.syncActiveMode === "push_only" ? "上传中..." : "上传到云端";
    $("#sync-pull-label").textContent =
      state.syncRunning && state.syncActiveMode === "pull_only" ? "下载中..." : "从云端下载";
    $("#sync-test-btn").textContent = state.syncTesting ? "正在测试..." : "测试连接";

    const progWrap = $("#sync-progress-wrap");
    progWrap.classList.toggle("visible", Boolean(state.syncProgress));
    if (state.syncProgress) {
      const pct = Math.min(100, Math.max(0, state.syncProgress.percent));
      $("#sync-progress-fill").style.width = `${pct}%`;
      $("#sync-progress-pct").textContent = `${pct}%`;
      $("#sync-progress-detail").textContent = state.syncProgress.detail || "正在同步...";
    }
  }

  // ==================== Remote Update Section ====================
  function renderUpdateSection() {
    if (!state.config) return;
    const upd = state.config.updates || {};
    $("#install-mode-pill").textContent =
      state.platform === "macos"
        ? state.isInstalledMode
          ? "macOS 应用包 · 支持一键下载 DMG"
          : "macOS 独立运行 · 支持下载 DMG"
        : state.isInstalledMode
        ? "安装版 · 支持静默升级"
        : "绿色版 · 支持向导升级";
    $("#auto-update-toggle").checked = upd.auto_check_on_open !== false;

    const checkBtn = $("#check-update-btn");
    checkBtn.disabled = state.updateChecking || state.updateInstalling;
    checkBtn.textContent = state.updateChecking ? "正在检查..." : "检查更新";

    const res = state.updateResult;
    const skipped = upd.skipped_version && res && upd.skipped_version === res.latest_version;
    const hasUpdate = Boolean(res && res.update_available && !skipped);
    $("#nav-update-badge").classList.toggle("visible", hasUpdate);

    const statusDesc = $("#update-status-desc");
    if (state.updateError) {
      statusDesc.textContent = `上次检查失败：${state.updateError}`;
    } else if (res && !res.update_available) {
      statusDesc.textContent = `当前已是最新版本 v${state.version}（支持自定义国内镜像清单地址）`;
    } else if (hasUpdate) {
      statusDesc.textContent = `检测到新版本 v${res.latest_version}，下载前强制验证 SHA-256 安全指纹`;
    } else {
      statusDesc.textContent =
        "仅在打开管理中心时按需检查，安装包下载前强制核验 SHA-256 指纹";
    }

    const banner = $("#update-available-banner");
    banner.classList.toggle("visible", hasUpdate);
    if (hasUpdate && res) {
      $("#update-ver-heading").textContent = `v${state.version} → v${res.latest_version}`;
      $("#update-size-label").textContent =
        res.installer_size_bytes > 0 ? formatMb(res.installer_size_bytes) : "";
      $("#update-notes-text").textContent =
        (res.notes || "").trim() || "包含性能优化与体验改进，推荐升级。";

      const installBtn = $("#install-update-btn");
      installBtn.disabled = state.updateInstalling;
      installBtn.textContent = state.updateInstalling
        ? "正在下载并校验..."
        : state.platform === "macos"
        ? "下载并打开 DMG 安装镜像"
        : state.isInstalledMode
        ? "下载并静默更新"
        : "下载并启动安装向导";
      $("#skip-update-btn").disabled = state.updateInstalling;

      const progWrap = $("#update-progress-wrap");
      progWrap.classList.toggle("visible", Boolean(state.updateProgress));
      if (state.updateProgress) {
        const pct = Math.min(100, Math.max(0, state.updateProgress.percent));
        $("#update-progress-fill").style.width = `${pct}%`;
        $("#update-progress-pct").textContent = `${pct}%`;
        const stageMap = {
          downloading: "正在流式下载安装包...",
          verifying_done: "SHA-256 指纹核验通过，正在安全停止旧后台...",
          launching: "正在拉起新版安装程序，管理窗口将自动关闭...",
        };
        $("#update-progress-stage").textContent =
          stageMap[state.updateProgress.stage] || "正在处理更新...";
      }
    }
  }

  async function runUpdateCheck(manual = true) {
    if (state.updateChecking || state.updateInstalling) return;
    const customUrl = $("#update-manifest-input")?.value?.trim() || "";
    state.updateChecking = true;
    state.updateError = null;
    renderUpdateSection();
    try {
      const res = await invoke("check_updates", {
        manifest_url: customUrl || null,
      });
      if (res?.config) state.config = res.config;
      state.updateResult = res?.result || null;
      if (manual) {
        if (state.updateResult?.update_available) {
          showToast(`发现新版本 v${state.updateResult.latest_version}`);
        } else {
          showToast(`当前已是最新版本 v${state.version}`);
        }
      }
    } catch (err) {
      state.updateError = err.message;
      if (manual) {
        showToast(`检查更新失败：${err.message}`);
      }
    } finally {
      state.updateChecking = false;
      renderUpdateSection();
    }
  }

  // ==================== First-Run 3-Step Onboarding ====================
  function openOnboarding(step = 1) {
    state.onboardingStep = step;
    renderOnboarding();
    $("#onboarding-backdrop").classList.add("open");
  }

  async function finishOnboarding(navigateToView = null, triggerImport = false) {
    $("#onboarding-backdrop").classList.remove("open");
    if (state.config && !state.config.onboarding_completed) {
      state.config.onboarding_completed = true;
      try {
        const res = await invoke("complete_onboarding");
        if (res?.config) state.config = res.config;
      } catch {
        // 忽略首次引导标记落盘异常，避免阻断用户使用
      }
    }
    if (navigateToView) switchView(navigateToView);
    if (triggerImport) importFiles();
  }

  function renderOnboarding() {
    const step = state.onboardingStep;
    $$("#ob-step-dots .ob-step-dot").forEach((el) => {
      const idx = Number(el.dataset.obDot);
      el.classList.toggle("active", idx === step);
      el.classList.toggle("done", idx < step);
    });

    $("#ob-prev-btn").style.visibility = step > 1 ? "visible" : "hidden";
    const nextBtn = $("#ob-next-btn");
    nextBtn.style.display = step < 3 ? "inline-flex" : "none";

    const body = $("#ob-body");
    if (step === 1) {
      const displays = getDisplays();
      const dispHtml =
        displays.length > 0
          ? displays
              .map(
                (s) => `
              <div class="ob-screen-item">
                <span><strong>屏幕 #${s.display.display_index}</strong> · ${escapeHtml(s.display.name)}</span>
                <span class="tabular" style="color:var(--text-secondary);">${s.display.bounds.width}×${s.display.bounds.height}${s.display.is_primary ? " · 主屏" : ""}</span>
              </div>`
              )
              .join("")
          : `<div class="ob-screen-item"><span>后台守护连接就绪后将自动识别你的物理显示器</span><span class="inline-pill">待命</span></div>`;

      body.innerHTML = `
        <div class="ob-hero">
          <div class="ob-hero-logo"><img src="logo_1a.png" alt="DozeWall" /></div>
          <div>
            <h3 class="ob-title">欢迎使用 DozeWall v${escapeHtml(state.version)}</h3>
            <p class="ob-desc">管理界面关闭即彻底退出（0 MB），纯原生后台常驻仅约 1.7 MB，4K 动态壁纸全屏游戏时自动归还 100% 显存。</p>
          </div>
        </div>
        <div class="ob-screen-list">${dispHtml}</div>
      `;
    } else if (step === 2) {
      const autostart = Boolean(state.config?.autostart_enabled);
      const gameRelease = state.config?.power_policy?.release_vram_on_fullscreen_game !== false;
      body.innerHTML = `
        <div>
          <h3 class="ob-title">推荐节能与启动偏好</h3>
          <p class="ob-desc">随时可在「智能休眠」或「通用与外观」中修改。</p>
        </div>
        <div class="plate">
          <div class="plate-row">
            <div class="row-text">
              <div class="row-title">登录系统时静默自启后台</div>
              <div class="row-desc">开机直接恢复桌面壁纸，不弹出任何窗口</div>
            </div>
            <label class="switch"><input type="checkbox" ${autostart ? "checked" : ""} id="ob-autostart" /><span class="slider"></span></label>
          </div>
          <div class="plate-row">
            <div class="row-text">
              <div class="row-title">全屏游戏与锁屏时释放显存</div>
              <div class="row-desc">仅退出被游戏覆盖屏幕的解码进程，零抢占显卡</div>
            </div>
            <label class="switch"><input type="checkbox" ${gameRelease ? "checked" : ""} id="ob-game" /><span class="slider"></span></label>
          </div>
        </div>
      `;
      $("#ob-autostart").addEventListener("change", async (e) => {
        try {
          const res = await invoke("set_autostart", { enabled: e.target.checked });
          if (res?.config) state.config = res.config;
          renderGeneralView();
        } catch (err) {
          e.target.checked = !e.target.checked;
          showToast(`设置开机自启失败：${err.message}`);
        }
      });
      $("#ob-game").addEventListener("change", async (e) => {
        const nextPolicy = {
          ...(state.config?.power_policy || {
            pause_when_occluded: true,
            pause_on_battery_saver: true,
          }),
          release_vram_on_fullscreen_game: e.target.checked,
        };
        try {
          const res = await invoke("update_power_policy", nextPolicy);
          if (res?.config) state.config = res.config;
          renderPowerView();
        } catch (err) {
          showToast(`更新策略失败：${err.message}`);
        }
      });
    } else {
      body.innerHTML = `
        <div>
          <h3 class="ob-title">挑选你的第一张壁纸</h3>
          <p class="ob-desc">支持本地 4K MP4 视频与高清图片，也可直接浏览内置的必应每日 4K 与 Wallhaven 动态源。</p>
        </div>
        <div class="ob-choice-grid">
          <button class="ob-choice-card" id="ob-pick-local">
            <span class="ob-choice-title">导入本地壁纸 / 视频</span>
            <span class="ob-choice-sub">选择电脑里的 MP4、PNG 或 JPG，静音播放自动走零拷贝硬解</span>
          </button>
          <button class="ob-choice-card" id="ob-go-discover">
            <span class="ob-choice-title">浏览发现壁纸</span>
            <span class="ob-choice-sub">国内直连必应每日 4K 精选与 Wallhaven 16:9 高清图库</span>
          </button>
        </div>
      `;
      $("#ob-pick-local").addEventListener("click", () => finishOnboarding("library", true));
      $("#ob-go-discover").addEventListener("click", () => finishOnboarding("discover", false));
    }
  }

  function renderAll() {
    renderDaemonChrome();
    renderMonitorStrip();
    renderLibraryView();
    renderDiscoverView();
    renderDisplaysView();
    renderPowerView();
    renderExtensionsView();
    renderGeneralView();
  }

  // ==================== Actions & Event Bindings ====================
  async function refreshDaemonState() {
    try {
      const res = await invoke("refresh_daemon");
      state.daemonOnline = Boolean(res?.daemon_online);
      state.diagnostics = res?.diagnostics || null;
      syncDraftFromSelectedDisplay();
      renderAll();
    } catch {
      state.daemonOnline = false;
      state.diagnostics = null;
      renderAll();
    }
  }

  async function importFiles() {
    try {
      const res = await invoke("import_local_files");
      if (res?.config) state.config = res.config;
      renderAll();
      if (res?.added > 0) {
        showToast(`已导入 ${res.added} 份本地壁纸`);
      }
    } catch (err) {
      showToast(`导入壁纸失败：${err.message}`);
    }
  }

  $("#import-local-btn").addEventListener("click", importFiles);
  $("#empty-import-btn").addEventListener("click", importFiles);
  $("#empty-go-discover").addEventListener("click", () => switchView("discover"));
  $("#quick-open-displays").addEventListener("click", () => switchView("displays"));
  $("#jump-add-source").addEventListener("click", () => switchView("extensions"));

  $("#library-search").addEventListener("input", (e) => {
    state.libraryQuery = e.target.value;
    renderLibraryView();
  });

  $$("[data-lib-filter]").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.libraryFilter = btn.dataset.libFilter;
      $$("[data-lib-filter]").forEach((b) => b.classList.toggle("active", b === btn));
      renderLibraryView();
    });
  });

  $("#quick-pause-btn").addEventListener("click", async () => {
    const nextPaused = !state.diagnostics?.manual_paused;
    try {
      const res = await invoke("set_manual_pause", { paused: nextPaused });
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderAll();
      showToast(nextPaused ? "已暂停动态壁纸（解码 0%）" : "已恢复动态壁纸播放");
    } catch (err) {
      showToast(`切换暂停失败：${err.message}`);
    }
  });

  $("#wake-daemon-btn").addEventListener("click", async () => {
    const btn = $("#wake-daemon-btn");
    btn.disabled = true;
    btn.textContent = "正在启动...";
    try {
      const res = await invoke("start_daemon");
      state.daemonOnline = Boolean(res?.daemon_online);
      state.diagnostics = res?.diagnostics || null;
      renderAll();
      showToast("后台守护进程 dozewalld 已就绪");
    } catch (err) {
      showToast(`启动后台失败：${err.message}`);
    } finally {
      btn.disabled = false;
      btn.textContent = "一键启动后台";
    }
  });

  $("#daemon-status-btn").addEventListener("click", async () => {
    if (!state.daemonOnline) {
      $("#wake-daemon-btn").click();
      return;
    }
    await refreshDaemonState();
    showToast("已刷新后台运行状态");
  });

  // Discover controls
  $("#discover-refresh-btn").addEventListener("click", loadDiscoverCatalog);
  $("#retry-source-btn").addEventListener("click", loadDiscoverCatalog);
  $("#discover-search").addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      state.discoverQuery = e.target.value;
      loadDiscoverCatalog();
    }
  });
  $$("#discover-cat-tabs .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.discoverCat = btn.dataset.cat;
      $$("#discover-cat-tabs .seg-btn").forEach((b) => b.classList.toggle("active", b === btn));
      renderDiscoverView();
    });
  });

  // Drawer controls
  $("#drawer-close").addEventListener("click", closeDrawer);
  $("#drawer-backdrop").addEventListener("click", closeDrawer);
  $("#drawer-reveal-btn").addEventListener("click", async () => {
    if (!state.inspectorWpId) return;
    try {
      await invoke("reveal_local_wallpaper", { id: state.inspectorWpId });
    } catch (err) {
      showToast(err.message);
    }
  });
  $("#drawer-remove-btn").addEventListener("click", async () => {
    if (!state.inspectorWpId) return;
    const wp = findLocalById(state.inspectorWpId);
    try {
      const res = await invoke("remove_local_wallpaper", { id: state.inspectorWpId });
      if (res?.config) state.config = res.config;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      closeDrawer();
      renderAll();
      showToast(`已从本地壁纸库移除「${wp ? wp.title : "壁纸"}」`);
    } catch (err) {
      showToast(`移除失败：${err.message}`);
    }
  });

  $$("#drawer-scale-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.draftScale = btn.dataset.dscale;
      $$("#drawer-scale-seg .seg-btn").forEach((b) => b.classList.toggle("active", b === btn));
      const disp = getSelectedDisplay();
      const wp = findLocalById(state.inspectorWpId);
      if (disp && wp && disp.desired_wallpaper?.path === wp.path) {
        applyWallpaperToDisplay(wp.id, disp.display.id);
      }
    });
  });

  $("#drawer-vol-slider").addEventListener("input", (e) => {
    state.draftVolume = Number(e.target.value);
    $("#drawer-vol-text").textContent =
      state.draftVolume === 0 ? "0%（静音零拷贝）" : `${state.draftVolume}%`;
  });
  $("#drawer-vol-slider").addEventListener("change", () => {
    const disp = getSelectedDisplay();
    const wp = findLocalById(state.inspectorWpId);
    if (disp && wp && disp.desired_wallpaper?.path === wp.path) {
      applyWallpaperToDisplay(wp.id, disp.display.id);
    }
  });

  // Displays view controls
  $$("#disp-scale-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const disp = getSelectedDisplay();
      if (!disp || !disp.desired_wallpaper) {
        showToast("当前屏幕尚未分配壁纸");
        return;
      }
      state.draftScale = btn.dataset.scale;
      const wp = findLocalByPath(disp.desired_wallpaper.path);
      if (wp) {
        await applyWallpaperToDisplay(wp.id, disp.display.id);
      } else {
        await invoke("apply_wallpaper", {
          display_id: disp.display.id,
          path: disp.desired_wallpaper.path,
          scale_mode: state.draftScale,
          volume_percent: state.draftVolume,
        });
        await refreshDaemonState();
      }
    });
  });

  $("#disp-volume-slider").addEventListener("input", (e) => {
    state.draftVolume = Number(e.target.value);
    $("#disp-volume-val").textContent = `${state.draftVolume}%`;
  });
  $("#disp-volume-slider").addEventListener("change", async () => {
    const disp = getSelectedDisplay();
    if (!disp || !disp.desired_wallpaper) return;
    await invoke("apply_wallpaper", {
      display_id: disp.display.id,
      path: disp.desired_wallpaper.path,
      scale_mode: disp.desired_wallpaper.scale_mode || "Fill",
      volume_percent: state.draftVolume,
    });
    await refreshDaemonState();
    showToast(`屏幕 #${disp.display.display_index} 音量已更新`);
  });

  $("#clear-display-btn").addEventListener("click", async () => {
    const disp = getSelectedDisplay();
    if (!disp) return;
    try {
      const res = await invoke("clear_display_wallpaper", { display_id: disp.display.id });
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderAll();
      showToast(`屏幕 #${disp.display.display_index} 已恢复系统默认壁纸`);
    } catch (err) {
      showToast(`清除壁纸失败：${err.message}`);
    }
  });

  // Power & Diagnostics controls
  $("#refresh-power-btn").addEventListener("click", async () => {
    await refreshDaemonState();
    await loadDiagnosticsBundle();
    showToast("已刷新实时状态与持久化日志");
  });

  $$("#diag-log-filter-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      state.logFilter = btn.dataset.logFilter || "all";
      renderDiagnosticsLogList();
    });
  });

  $("#copy-diag-report-btn").addEventListener("click", async () => {
    const bundle = await loadDiagnosticsBundle();
    const text = bundle?.report_text || state.logReportText;
    if (!text) {
      showToast("暂无可复制的诊断信息");
      return;
    }
    const ok = await copyTextToClipboard(text);
    showToast(
      ok
        ? "已复制完整诊断与脱敏日志，可直接粘贴用于反馈问题"
        : "复制失败，请点击「导出报告」保存为文本文件"
    );
  });

  $("#export-diag-report-btn").addEventListener("click", async () => {
    try {
      const res = await invoke("export_diagnostics_report");
      if (typeof res?.logs_bytes === "number") state.logsBytes = res.logs_bytes;
      await loadDiagnosticsBundle();
      showToast("已导出脱敏排障报告 dozewall-diagnostics.txt");
    } catch (err) {
      showToast(`导出诊断报告失败：${err.message}`);
    }
  });

  $("#open-logs-dir-btn").addEventListener("click", async () => {
    try {
      await invoke("open_logs_dir");
    } catch (err) {
      showToast(`打开日志目录失败：${err.message}`);
    }
  });

  $("#clear-logs-btn").addEventListener("click", async () => {
    try {
      const res = await invoke("clear_logs");
      state.logLines = [];
      state.logsBytes = Number(res?.logs_bytes || 0);
      renderDiagnosticsLogList();
      showToast(`已清空本地日志文件（释放 ${formatLogBytes(res?.freed_bytes || 0)}）`);
    } catch (err) {
      showToast(`清空日志失败：${err.message}`);
    }
  });
  $("#reattach-desktop-btn").addEventListener("click", async () => {
    try {
      await invoke("reattach_desktop");
      await refreshDaemonState();
      showToast("已重新校准桌面壁纸夹层");
    } catch (err) {
      showToast(`校准失败：${err.message}`);
    }
  });

  async function submitPolicyUpdate() {
    const policy = {
      pause_when_occluded: $("#policy-occluded").checked,
      release_vram_on_fullscreen_game: $("#policy-game").checked,
      pause_on_battery_saver: $("#policy-battery").checked,
    };
    try {
      const res = await invoke("update_power_policy", policy);
      if (res?.config) state.config = res.config;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderPowerView();
      showToast("省电与游戏规则已实时生效");
    } catch (err) {
      showToast(`更新策略失败：${err.message}`);
    }
  }
  $("#policy-occluded").addEventListener("change", submitPolicyUpdate);
  $("#policy-game").addEventListener("change", submitPolicyUpdate);
  $("#policy-battery").addEventListener("change", submitPolicyUpdate);

  // Add custom JSON source form
  $("#add-source-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    const name = $("#new-source-name").value.trim();
    const url = $("#new-source-url").value.trim();
    if (!name || !url) return;
    try {
      const res = await invoke("add_source", { name, url, kind: "json_feed" });
      if (res?.config) state.config = res.config;
      $("#new-source-name").value = "";
      $("#new-source-url").value = "";
      state.discoverLoadedOnce = false;
      renderAll();
      showToast(`已接入动态壁纸源「${name}」`);
    } catch (err) {
      showToast(`添加动态源失败：${err.message}`);
    }
  });

  // Playlist extension controls
  $$("#playlist-interval-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", async () => {
      if (!state.config) return;
      const nextExt = {
        ...state.config.extensions,
        playlist_interval_minutes: Number(btn.dataset.iv),
      };
      try {
        const res = await invoke("update_extensions", nextExt);
        if (res?.config) state.config = res.config;
        renderExtensionsView();
        showToast(`定时轮播间隔已设为每 ${btn.textContent}`);
      } catch (err) {
        showToast(`保存轮播设置失败：${err.message}`);
      }
    });
  });

  $("#playlist-shuffle-toggle").addEventListener("change", async (e) => {
    if (!state.config) return;
    const nextExt = {
      ...state.config.extensions,
      playlist_shuffle: e.target.checked,
    };
    try {
      const res = await invoke("update_extensions", nextExt);
      if (res?.config) state.config = res.config;
      showToast(e.target.checked ? "已开启随机顺序轮播" : "已切换为顺序轮播");
    } catch (err) {
      showToast(`保存轮播设置失败：${err.message}`);
    }
  });

  $$("#playlist-scope-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      const scope = btn.dataset.plScope;
      saveExtensionsPatch(
        { playlist_scope: scope },
        scope === "selected_only"
          ? "已切换为仅轮播自选清单（请在下方勾选壁纸）"
          : "已切换为轮播全部本地壁纸库"
      );
    });
  });

  $("#playlist-select-all-btn").addEventListener("click", () => {
    const allIds = getLibrary().map((w) => w.id);
    saveExtensionsPatch(
      { playlist_scope: "selected_only", playlist_wallpaper_ids: allIds },
      `已全选 ${allIds.length} 份壁纸加入轮播清单`
    );
  });

  $("#playlist-clear-sel-btn").addEventListener("click", () => {
    saveExtensionsPatch(
      { playlist_scope: "selected_only", playlist_wallpaper_ids: [] },
      "已清空自选轮播清单"
    );
  });

  // Day/Night Auto-Switch extension controls
  async function saveExtensionsPatch(patch, toastMsg) {
    if (!state.config) return;
    const nextExt = { ...state.config.extensions, ...patch };
    try {
      const res = await invoke("update_extensions", nextExt);
      if (res?.config) state.config = res.config;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderAll();
      if (toastMsg) showToast(toastMsg);
    } catch (err) {
      renderExtensionsView();
      showToast(`保存扩展设置失败：${err.message}`);
    }
  }

  $$("#daynight-mode-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      const mode = btn.dataset.dnMode;
      saveExtensionsPatch(
        { daynight_mode: mode },
        mode === "system_theme" ? "已切换为跟随系统深浅色自动换壁纸" : "已切换为按本地时间段自动换壁纸"
      );
    });
  });

  $("#daynight-save-time-btn").addEventListener("click", async () => {
    const dayMin = timeStrToMinutes($("#daynight-day-time").value, 420);
    const nightMin = timeStrToMinutes($("#daynight-night-time").value, 1140);
    if (dayMin === nightMin) {
      showToast("日间与夜间开始时间不能完全相同");
      return;
    }
    await saveExtensionsPatch(
      {
        daynight_day_start_minutes: dayMin,
        daynight_night_start_minutes: nightMin,
      },
      `已保存日夜时段：日间 ${minutesToTimeStr(dayMin)} / 夜间 ${minutesToTimeStr(nightMin)}`
    );
    hydrateDayNightTimeInputs();
  });

  $("#daynight-day-select").addEventListener("change", (e) => {
    const val = e.target.value || null;
    saveExtensionsPatch(
      { daynight_day_wallpaper_id: val },
      val ? "已更新日间 / 浅色壁纸" : "已清除日间壁纸绑定"
    );
  });

  $("#daynight-night-select").addEventListener("change", (e) => {
    const val = e.target.value || null;
    saveExtensionsPatch(
      { daynight_night_wallpaper_id: val },
      val ? "已更新夜间 / 深色壁纸" : "已清除夜间壁纸绑定"
    );
  });

  // Global Hotkeys extension controls (Click-to-Record)
  function mapKeyEventToCanonicalMainKey(e) {
    const code = e.code || "";
    if (/^Key[A-Z]$/.test(code)) return code.slice(3);
    if (/^Digit[0-9]$/.test(code)) return code.slice(5);
    if (/^F([1-9]|1[0-2])$/.test(code)) return code;
    if (code === "Space") return "Space";
    if (code === "ArrowUp") return "Up";
    if (code === "ArrowDown") return "Down";
    if (code === "ArrowLeft") return "Left";
    if (code === "ArrowRight") return "Right";
    return null;
  }

  $$("[data-hk-key]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const field = btn.dataset.hkKey;
      state.recordingHotkeyField = state.recordingHotkeyField === field ? null : field;
      renderHotkeysView();
    });
  });

  $$("[data-hk-enable]").forEach((chk) => {
    chk.addEventListener("change", (e) => {
      if (!state.config) return;
      const field = chk.dataset.hkEnable;
      const prev = state.config.extensions?.[field] || { enabled: true, shortcut: "" };
      saveExtensionsPatch(
        { [field]: { ...prev, enabled: e.target.checked } },
        e.target.checked ? "已启用该全局快捷键" : "已停用该全局快捷键"
      );
    });
  });

  $("#hk-reset-btn").addEventListener("click", () => {
    state.recordingHotkeyField = null;
    saveExtensionsPatch(
      {
        hotkey_toggle_pause: { enabled: true, shortcut: "Ctrl+Alt+Shift+P" },
        hotkey_next_wallpaper: { enabled: true, shortcut: "Ctrl+Alt+Shift+N" },
        hotkey_toggle_icons: { enabled: true, shortcut: "Ctrl+Alt+Shift+D" },
      },
      "已恢复默认防冲突快捷键组合"
    );
  });

  window.addEventListener("keydown", (e) => {
    if (!state.recordingHotkeyField) return;
    e.preventDefault();
    e.stopPropagation();

    if (e.key === "Escape") {
      state.recordingHotkeyField = null;
      renderHotkeysView();
      return;
    }

    // 仅按下单独修饰键时等待主按键
    if (["Control", "Alt", "Shift", "Meta"].includes(e.key)) {
      return;
    }

    const mainKey = mapKeyEventToCanonicalMainKey(e);
    if (!mainKey) {
      showToast("仅支持字母 A-Z、数字 0-9、F1-F12、空格或方向键");
      return;
    }
    if (!e.ctrlKey && !e.altKey && !e.metaKey) {
      showToast("为防干扰打字，请至少同时按住 Ctrl、Alt/Option 或 Cmd/Win 之一");
      return;
    }

    const parts = [];
    if (e.ctrlKey) parts.push("Ctrl");
    if (e.altKey) parts.push("Alt");
    if (e.shiftKey) parts.push("Shift");
    if (e.metaKey) parts.push("Meta");
    parts.push(mainKey);
    const combo = parts.join("+");

    const field = state.recordingHotkeyField;
    state.recordingHotkeyField = null;
    const prev = state.config?.extensions?.[field] || { enabled: true, shortcut: combo };
    saveExtensionsPatch(
      { [field]: { ...prev, enabled: true, shortcut: combo } },
      `已更新快捷键：${formatHotkeyDisplay(combo)}`
    );
  });

  // General & Appearance controls
  $$("#theme-picker .theme-opt").forEach((btn) => {
    btn.addEventListener("click", () => {
      const choice = btn.dataset.themeChoice;
      const label = choice === "system" ? "跟随系统" : choice === "dark" ? "深色" : "明亮";
      saveUiPref({ theme: choice }, `已切换外观：${label}`);
    });
  });

  $$("[data-quick-theme]").forEach((btn) => {
    btn.addEventListener("click", () => {
      const choice = btn.dataset.quickTheme;
      saveUiPref({ theme: choice }, `已切换外观：${choice === "dark" ? "深色" : "明亮"}`);
    });
  });

  $$("#accent-picker .accent-dot").forEach((btn) => {
    btn.addEventListener("click", () => {
      saveUiPref({ accent: btn.dataset.accentChoice }, `已切换强调色：${btn.getAttribute("aria-label")}`);
    });
  });

  $("#autostart-toggle").addEventListener("change", async (e) => {
    try {
      const res = await invoke("set_autostart", { enabled: e.target.checked });
      if (res?.config) state.config = res.config;
      showToast(e.target.checked ? "已开启开机静默自启后台" : "已关闭开机自启");
    } catch (err) {
      e.target.checked = !e.target.checked;
      showToast(`设置开机自启失败：${err.message}`);
    }
  });

  $("#tray-icon-toggle").addEventListener("change", (e) => {
    saveUiPref(
      { show_tray_icon: e.target.checked },
      e.target.checked ? "已恢复显示系统托盘图标" : "已隐藏系统托盘图标"
    );
  });

  async function saveDesktopIconPrefs(patch, toastLabel) {
    if (!state.config) return;
    const base = state.config.desktop_icons || {
      hide_desktop_icons: false,
      double_click_toggle: false,
      restore_on_exit: true,
    };
    const currentHidden =
      typeof state.diagnostics?.desktop_icons_hidden === "boolean"
        ? state.diagnostics.desktop_icons_hidden
        : Boolean(base.hide_desktop_icons);
    const nextPrefs = {
      hide_desktop_icons: currentHidden,
      double_click_toggle: Boolean(base.double_click_toggle),
      restore_on_exit: base.restore_on_exit !== false,
      ...patch,
    };
    try {
      const res = await invoke("update_desktop_icon_preferences", nextPrefs);
      if (res?.config) state.config = res.config;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderGeneralView();
      if (toastLabel) showToast(toastLabel);
    } catch (err) {
      renderGeneralView();
      showToast(`更新桌面图标设置失败：${err.message}`);
    }
  }

  $("#hide-desktop-icons-toggle").addEventListener("change", (e) => {
    saveDesktopIconPrefs(
      { hide_desktop_icons: e.target.checked },
      e.target.checked ? "已隐藏 Windows 桌面图标" : "已恢复显示 Windows 桌面图标"
    );
  });

  $("#dblclick-desktop-icons-toggle").addEventListener("change", (e) => {
    saveDesktopIconPrefs(
      { double_click_toggle: e.target.checked },
      e.target.checked
        ? "已开启双击桌面空白处切换图标（仅桌面激活时监听）"
        : "已关闭双击桌面空白处切换图标"
    );
  });

  $("#restore-icons-on-exit-toggle").addEventListener("change", (e) => {
    saveDesktopIconPrefs(
      { restore_on_exit: e.target.checked },
      e.target.checked ? "已开启退出软件时自动恢复桌面图标" : "已关闭退出时自动恢复桌面图标"
    );
  });

  $("#sync-static-sys-wp-toggle").addEventListener("change", async (e) => {
    if (!state.config) return;
    const enabled = e.target.checked;
    try {
      const res = await invoke("set_static_system_wallpaper_sync", { enabled });
      if (res?.config) state.config = res.config;
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      renderGeneralView();
      showToast(
        enabled
          ? "已开启静态壁纸同步写入 Windows 系统桌面（退出自动还原）"
          : "已关闭并还原 Windows 系统原生壁纸"
      );
    } catch (err) {
      renderGeneralView();
      showToast(`切换系统桌面同步失败：${err.message}`);
    }
  });

  $("#shutdown-daemon-btn").addEventListener("click", async () => {
    try {
      await invoke("shutdown_daemon");
      state.daemonOnline = false;
      state.diagnostics = null;
      renderAll();
      showToast("已安全退出后台守护并恢复系统原生壁纸");
    } catch (err) {
      showToast(`停止后台失败：${err.message}`);
    }
  });

  $("#clear-cache-btn").addEventListener("click", async () => {
    try {
      const res = await invoke("clear_cache");
      state.cacheBytes = res?.cache_bytes || 0;
      renderGeneralView();
      showToast(`已清理 ${formatMb(res?.freed_bytes || 0)} 缩略图缓存`);
    } catch (err) {
      showToast(`清理缓存失败：${err.message}`);
    }
  });

  // Custom Wallpapers Storage Directory controls
  $("#open-wp-dir-btn").addEventListener("click", async () => {
    try {
      await invoke("open_wallpapers_dir");
    } catch (err) {
      showToast(`打开目录失败：${err.message}`);
    }
  });

  $("#change-wp-dir-btn").addEventListener("click", async () => {
    try {
      const res = await invoke("pick_wallpapers_dir");
      if (res?.config) state.config = res.config;
      if (res?.wallpapers_dir_display) state.wallpapersDirDisplay = res.wallpapers_dir_display;
      if (typeof res?.wallpapers_bytes === "number") state.wallpapersBytes = res.wallpapers_bytes;
      if (typeof res?.is_custom_wallpapers_dir === "boolean") {
        state.isCustomWallpapersDir = res.is_custom_wallpapers_dir;
      }
      renderAll();
      if (res?.changed) {
        showToast(
          res.moved > 0
            ? `壁纸目录已更新，并自动迁移了 ${res.moved} 份已有壁纸`
            : "已更改壁纸存储目录"
        );
      }
    } catch (err) {
      showToast(`更改存储目录失败：${err.message}`);
    }
  });

  $("#reset-wp-dir-btn").addEventListener("click", async () => {
    try {
      const res = await invoke("reset_wallpapers_dir");
      if (res?.config) state.config = res.config;
      if (res?.wallpapers_dir_display) state.wallpapersDirDisplay = res.wallpapers_dir_display;
      if (typeof res?.wallpapers_bytes === "number") state.wallpapersBytes = res.wallpapers_bytes;
      state.isCustomWallpapersDir = Boolean(res?.is_custom_wallpapers_dir);
      renderAll();
      showToast(
        res?.moved > 0
          ? `已恢复默认壁纸目录，并迁回 ${res.moved} 份壁纸`
          : "已恢复默认壁纸存储目录"
      );
    } catch (err) {
      showToast(`恢复默认目录失败：${err.message}`);
    }
  });

  $("#jump-open-sync-btn").addEventListener("click", async () => {
    if (state.config && !state.config.extensions?.sync_enabled) {
      const nextExt = { ...state.config.extensions, sync_enabled: true };
      try {
        const res = await invoke("update_extensions", nextExt);
        if (res?.config) state.config = res.config;
        renderExtensionsView();
      } catch (err) {
        showToast(`启用同步扩展失败：${err.message}`);
        return;
      }
    }
    switchView("ext-sync");
  });

  // WebDAV Cloud Sync event bindings & on-demand auto-sync orchestration
  const AUTO_SYNC_OPEN_COOLDOWN_SECS = 600; // 开界面自动同步冷却 10 分钟
  const AUTO_PUSH_DEBOUNCE_MS = 5000; // 本机改动后防抖 5 秒再自动上传
  const AUTO_PUSH_ACTION_CATEGORY = {
    update_ui_preferences: "settings",
    update_power_policy: "settings",
    update_extensions: "settings",
    add_source: "sources",
    remove_source: "sources",
    toggle_source: "sources",
    import_local_files: "wallpapers",
    download_and_apply: "wallpapers",
    remove_local_wallpaper: "wallpapers",
    apply_wallpaper: "wallpapers",
  };
  let autoPushTimer = null;

  function cancelScheduledAutoPush() {
    if (autoPushTimer) {
      clearTimeout(autoPushTimer);
      autoPushTimer = null;
    }
    if (state.syncPendingAutoPush) {
      state.syncPendingAutoPush = false;
      renderSyncView();
    }
  }

  function maybeScheduleAutoPushForAction(action, result) {
    const category = AUTO_PUSH_ACTION_CATEGORY[action];
    if (!category || !isWebDavReadyForAutoSync()) return;
    const sync = state.config?.sync || {};
    if (sync.auto_push_on_change === false) return;
    if (category === "settings" && sync.sync_settings === false) return;
    if (category === "sources" && sync.sync_sources === false) return;
    if (category === "wallpapers" && sync.sync_wallpapers === false) return;
    if (action === "import_local_files" && !(result?.added > 0)) return;

    if (autoPushTimer) clearTimeout(autoPushTimer);
    state.syncPendingAutoPush = true;
    if (state.activeView === "ext-sync") renderSyncView();
    autoPushTimer = setTimeout(() => {
      autoPushTimer = null;
      state.syncPendingAutoPush = false;
      runAutoSync("auto_push");
    }, AUTO_PUSH_DEBOUNCE_MS);
  }

  async function runAutoSync(mode) {
    if (!isWebDavReadyForAutoSync() || state.syncRunning || state.syncTesting) {
      renderSyncView();
      return;
    }
    state.syncRunning = true;
    state.syncActiveMode = mode;
    state.syncProgress = {
      stage: "connecting",
      detail: mode === "auto_push" ? "检测到本机改动，正在自动增量上传..." : "正在自动同步云端变更...",
      percent: 8,
    };
    renderGeneralView();
    try {
      // 自动同步只使用已安全保存的服务器配置与系统凭据，绝不触碰用户可能正在编辑的输入框草稿
      const res = await invoke("run_webdav_sync", { mode });
      if (res?.config) state.config = res.config;
      if (typeof res?.wallpapers_bytes === "number") state.wallpapersBytes = res.wallpapers_bytes;
      if (typeof res?.has_sync_password === "boolean") {
        state.hasSyncPassword = res.has_sync_password;
      }
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      state.discoverLoadedOnce = false;
      const summary = res?.report?.summary || "已与云端保持一致";
      state.syncFeedback = {
        tone: "ok",
        message: `${mode === "auto_push" ? "自动上传完成" : "打开界面自动同步完成"}：${summary}`,
      };
      renderAll();
      if (mode === "auto_push" || res?.report?.downloaded_files > 0 || res?.report?.settings_updated) {
        showToast(`${mode === "auto_push" ? "已自动同步到云端" : "已自动同步云端变更"}：${summary}`);
      }
    } catch (err) {
      // 自动同步遇到断网等异常时仅静默记录在同步页状态栏，不弹窗打扰日常使用
      state.syncFeedback = {
        tone: "err",
        message: `自动同步未能完成（可稍后点击手动同步）：${err.message}`,
      };
    } finally {
      state.syncRunning = false;
      state.syncActiveMode = null;
      setTimeout(() => {
        if (!state.syncRunning) {
          state.syncProgress = null;
          renderSyncView();
        }
      }, 1500);
      renderGeneralView();
    }
  }

  function collectSyncOptionsFromUi() {
    const base = state.config?.sync || {};
    return {
      ...base,
      auto_sync_on_open: $("#sync-opt-auto-open").checked,
      auto_push_on_change: $("#sync-opt-auto-push").checked,
      sync_settings: $("#sync-opt-settings").checked,
      sync_sources: $("#sync-opt-sources").checked,
      sync_wallpapers: $("#sync-opt-wallpapers").checked,
      auto_apply_primary_wallpaper: $("#sync-opt-auto-apply").checked,
    };
  }

  async function saveSyncServerConfig() {
    const endpointUrl = $("#sync-endpoint-input").value.trim();
    const username = $("#sync-user-input").value.trim();
    const pwd = $("#sync-pass-input").value;
    const nextSync = {
      ...collectSyncOptionsFromUi(),
      endpoint_url: endpointUrl,
      username,
    };
    try {
      const res = await invoke("save_sync_config", {
        sync: nextSync,
        password: pwd || null,
      });
      if (res?.config) state.config = res.config;
      if (typeof res?.has_sync_password === "boolean") {
        state.hasSyncPassword = res.has_sync_password;
      }
      // 保存成功后仅清空敏感密码框，并在配置完整时自动折叠隐藏服务器信息
      hydrateSyncFormInputs();
      if (pwd) $("#sync-pass-input").value = "";
      const configured = isWebDavConfigured();
      if (configured) {
        state.syncFormExpanded = false;
        state.syncServerFeedback = null;
      }
      const msg = pwd
        ? "服务器配置已保存并折叠隐藏，敏感密码已加密存入系统凭据库。"
        : configured
        ? "WebDAV 服务器配置已保存并折叠隐藏。"
        : "已保存服务器配置。";
      state.syncFeedback = { tone: "ok", message: msg };
      renderGeneralView();
      showToast(msg);
    } catch (err) {
      // 保存失败时不清空任何用户输入，原样保留并清晰展示错误原因
      state.syncServerFeedback = { tone: "err", message: `保存失败：${err.message}` };
      renderSyncView();
      showToast(`保存同步配置失败：${err.message}`);
    }
  }

  async function saveSyncOptions(extraPatch = {}, toastMsg = null) {
    // 切换同步内容与自动触发开关时，不改动、不清空服务器表单中的未保存草稿与密码
    const nextSync = { ...collectSyncOptionsFromUi(), ...extraPatch };
    try {
      const res = await invoke("save_sync_config", {
        sync: nextSync,
        password: null,
      });
      if (res?.config) state.config = res.config;
      if (typeof res?.has_sync_password === "boolean") {
        state.hasSyncPassword = res.has_sync_password;
      }
      if (nextSync.auto_push_on_change === false) {
        cancelScheduledAutoPush();
      }
      renderGeneralView();
      if (toastMsg) showToast(toastMsg);
    } catch (err) {
      renderSyncView();
      showToast(`保存同步选项失败：${err.message}`);
    }
  }

  $("#sync-toggle-form-btn").addEventListener("click", () => {
    state.syncFormExpanded = !state.syncFormExpanded;
    renderSyncView();
  });
  $("#general-quick-sync-btn").addEventListener("click", () => triggerWebDavSync("bidirectional"));
  $("#sync-save-btn").addEventListener("click", () => saveSyncServerConfig());
  $("#sync-opt-auto-open").addEventListener("change", (e) =>
    saveSyncOptions(
      {},
      e.target.checked ? "已开启打开管理界面时自动双向同步" : "已关闭打开界面自动同步"
    )
  );
  $("#sync-opt-auto-push").addEventListener("change", (e) =>
    saveSyncOptions(
      {},
      e.target.checked ? "已开启本机改动 5 秒后自动增量上传" : "已关闭改动后自动上传（仅手动或开窗同步）"
    )
  );
  $("#sync-opt-settings").addEventListener("change", () =>
    saveSyncOptions({}, "已更新同步内容选项")
  );
  $("#sync-opt-sources").addEventListener("change", () =>
    saveSyncOptions({}, "已更新同步内容选项")
  );
  $("#sync-opt-wallpapers").addEventListener("change", () =>
    saveSyncOptions({}, "已更新同步内容选项")
  );
  $("#sync-opt-auto-apply").addEventListener("change", () =>
    saveSyncOptions({}, "已更新同步后应用偏好")
  );
  $$("#sync-max-mb-seg .seg-btn").forEach((btn) => {
    btn.addEventListener("click", () => {
      const mb = Number(btn.dataset.maxmb);
      saveSyncOptions(
        { max_file_size_mb: mb },
        mb === 0 ? "已设为不限制单文件同步体积" : `单文件同步上限已设为 ${mb} MB`
      );
    });
  });

  $("#sync-clear-pwd-btn").addEventListener("click", async () => {
    try {
      await invoke("clear_sync_password");
      state.hasSyncPassword = false;
      $("#sync-pass-input").value = "";
      cancelScheduledAutoPush();
      state.syncServerFeedback = {
        tone: "info",
        message: "已从系统凭据管理器清除已保存的 WebDAV 密码。",
      };
      renderGeneralView();
      showToast("已从系统凭据管理器清除 WebDAV 密码");
    } catch (err) {
      state.syncServerFeedback = { tone: "err", message: `清除密码失败：${err.message}` };
      renderSyncView();
      showToast(`清除密码失败：${err.message}`);
    }
  });

  $("#sync-test-btn").addEventListener("click", async () => {
    if (state.syncTesting || state.syncRunning) return;
    // 先读取用户输入，绝不因重新渲染清空任何输入框；测试全过程保留用户输入内容
    const endpointUrl = $("#sync-endpoint-input").value.trim();
    const username = $("#sync-user-input").value.trim();
    const password = $("#sync-pass-input").value;

    state.syncTesting = true;
    state.syncServerFeedback = {
      tone: "info",
      message: "正在连接 WebDAV 服务器并验证账号与目录权限...",
    };
    renderSyncView();
    try {
      const res = await invoke("test_webdav_connection", {
        endpoint_url: endpointUrl,
        username,
        password: password || null,
      });
      const verifiedUrl = res?.endpoint_url || endpointUrl;
      state.syncServerFeedback = {
        tone: "ok",
        message: `连接成功：已验证 ${verifiedUrl} 可正常访问。点击右侧「保存服务器配置」即可保存并自动折叠隐藏信息（敏感密码将加密存入系统凭据库）。`,
      };
      showToast("WebDAV 服务器连接成功！");
    } catch (err) {
      state.syncServerFeedback = { tone: "err", message: `连接测试失败：${err.message}` };
      showToast(err.message);
    } finally {
      state.syncTesting = false;
      renderSyncView();
    }
  });

  async function triggerWebDavSync(mode) {
    if (state.syncRunning || state.syncTesting) return;
    const endpointUrl = $("#sync-endpoint-input").value.trim();
    const username = $("#sync-user-input").value.trim();
    const password = $("#sync-pass-input").value;

    if (!endpointUrl && !isWebDavConfigured()) {
      state.syncFormExpanded = true;
      state.syncServerFeedback = {
        tone: "info",
        message: "请先填写 WebDAV 同步文件夹地址、用户名与密码并保存，再开始手动同步。",
      };
      renderSyncView();
      $("#sync-endpoint-input").focus();
      showToast("请先配置 WebDAV 服务器信息");
      return;
    }

    cancelScheduledAutoPush();
    state.syncRunning = true;
    state.syncActiveMode = mode;
    state.syncFeedback = null;
    const startLabel =
      mode === "push_only"
        ? "正在连接 WebDAV 准备上传..."
        : mode === "pull_only"
        ? "正在连接 WebDAV 准备下载..."
        : "正在连接 WebDAV 准备双向同步...";
    state.syncProgress = { stage: "connecting", detail: startLabel, percent: 5 };
    renderGeneralView();
    try {
      const res = await invoke("run_webdav_sync", {
        mode,
        endpoint_url: endpointUrl,
        username,
        password: password || null,
      });
      if (res?.config) state.config = res.config;
      if (typeof res?.wallpapers_bytes === "number") state.wallpapersBytes = res.wallpapers_bytes;
      if (typeof res?.has_sync_password === "boolean") {
        state.hasSyncPassword = res.has_sync_password;
      }
      if (res?.diagnostics) state.diagnostics = res.diagnostics;
      // 同步成功后已持久化地址/账号与密码，清空敏感密码框并自动折叠服务器卡片
      hydrateSyncFormInputs();
      if (password) $("#sync-pass-input").value = "";
      if (isWebDavConfigured()) {
        state.syncFormExpanded = false;
        state.syncServerFeedback = null;
      }
      state.discoverLoadedOnce = false;
      const summary = res?.report?.summary || "两端已保持一致";
      const actionTitle =
        mode === "push_only" ? "上传完成" : mode === "pull_only" ? "下载完成" : "双向同步完成";
      state.syncFeedback = { tone: "ok", message: `${actionTitle}：${summary}` };
      renderAll();
      showToast(`${actionTitle}：${summary}`);
    } catch (err) {
      // 同步失败时不清空任何输入内容，方便用户对照报错修改
      state.syncFeedback = { tone: "err", message: `同步失败：${err.message}` };
      showToast(`同步失败：${err.message}`);
    } finally {
      state.syncRunning = false;
      state.syncActiveMode = null;
      setTimeout(() => {
        if (!state.syncRunning) {
          state.syncProgress = null;
          renderSyncView();
        }
      }, 1800);
      renderGeneralView();
    }
  }

  $("#sync-bidirectional-btn").addEventListener("click", () => triggerWebDavSync("bidirectional"));
  $("#sync-push-btn").addEventListener("click", () => triggerWebDavSync("push_only"));
  $("#sync-pull-btn").addEventListener("click", () => triggerWebDavSync("pull_only"));

  // Remote Update event bindings
  $("#check-update-btn").addEventListener("click", () => runUpdateCheck(true));
  $("#auto-update-toggle").addEventListener("change", async (e) => {
    if (!state.config) return;
    const nextUpd = { ...state.config.updates, auto_check_on_open: e.target.checked };
    try {
      const res = await invoke("update_update_preferences", nextUpd);
      if (res?.config) state.config = res.config;
      showToast(e.target.checked ? "已开启打开界面时按需检查更新" : "已切换为仅手动检查更新");
    } catch (err) {
      e.target.checked = !e.target.checked;
      showToast(`保存更新设置失败：${err.message}`);
    }
  });
  $("#save-manifest-btn").addEventListener("click", async () => {
    if (!state.config) return;
    const url = $("#update-manifest-input").value.trim();
    const nextUpd = { ...state.config.updates, manifest_url: url };
    try {
      const res = await invoke("update_update_preferences", nextUpd);
      if (res?.config) state.config = res.config;
      hydrateUpdateManifestInput();
      renderUpdateSection();
      showToast("已保存远程更新清单地址");
    } catch (err) {
      showToast(`更新源地址无效：${err.message}`);
    }
  });
  $("#reset-manifest-btn").addEventListener("click", async () => {
    if (!state.config) return;
    const nextUpd = { ...state.config.updates, manifest_url: state.defaultManifestUrl || "" };
    try {
      const res = await invoke("update_update_preferences", nextUpd);
      if (res?.config) state.config = res.config;
      hydrateUpdateManifestInput();
      renderUpdateSection();
      showToast("已恢复默认 GitHub Releases 更新源");
    } catch (err) {
      showToast(`恢复默认失败：${err.message}`);
    }
  });
  $("#skip-update-btn").addEventListener("click", async () => {
    if (!state.config || !state.updateResult) return;
    const ver = state.updateResult.latest_version;
    const nextUpd = { ...state.config.updates, skipped_version: ver };
    try {
      const res = await invoke("update_update_preferences", nextUpd);
      if (res?.config) state.config = res.config;
      renderUpdateSection();
      showToast(`已忽略版本 v${ver}`);
    } catch (err) {
      showToast(`保存失败：${err.message}`);
    }
  });
  $("#install-update-btn").addEventListener("click", async () => {
    const res = state.updateResult;
    if (!res || state.updateInstalling) return;
    state.updateInstalling = true;
    state.updateProgress = { stage: "downloading", percent: 2 };
    renderUpdateSection();
    try {
      await invoke("download_and_install_update", {
        installer_url: res.installer_url,
        installer_sha256: res.installer_sha256,
        version: res.latest_version,
        silent: state.isInstalledMode,
      });
      showToast("安装程序已启动，即将自动完成升级...");
    } catch (err) {
      state.updateInstalling = false;
      state.updateProgress = null;
      renderUpdateSection();
      showToast(`更新失败：${err.message}`);
    }
  });

  // Onboarding controls
  $("#ob-skip-btn").addEventListener("click", () => finishOnboarding());
  $("#ob-prev-btn").addEventListener("click", () => {
    if (state.onboardingStep > 1) {
      state.onboardingStep -= 1;
      renderOnboarding();
    }
  });
  $("#ob-next-btn").addEventListener("click", () => {
    if (state.onboardingStep < 3) {
      state.onboardingStep += 1;
      renderOnboarding();
    }
  });
  $("#reopen-onboarding-btn").addEventListener("click", () => openOnboarding(1));

  // Cross-platform In-App Uninstall Modal
  function openUninstallModal() {
    const descEl = $("#uninstall-modal-desc");
    const dataRow = $("#uninstall-remove-data-row");
    const dataDirDesc = $("#uninstall-data-dir-desc");
    const confirmBtn = $("#uninstall-confirm-btn");
    $("#uninstall-remove-data-toggle").checked = false;
    confirmBtn.disabled = false;
    confirmBtn.textContent =
      state.uninstallMode === "windows_installer" ? "启动卸载向导" : "确认卸载";

    if (state.uninstallMode === "macos_app_bundle") {
      descEl.textContent =
        "点击「确认卸载」后，DozeWall 将自动停止后台守护并恢复原桌面，移除登录开机自启配置与钥匙串中的 WebDAV 密码，再将 DozeWall.app 安全移入废纸篓并退出。";
      dataRow.style.display = "block";
    } else if (state.uninstallMode === "windows_installer") {
      descEl.textContent =
        "将启动 Windows 标准卸载向导，卸载前会自动恢复原桌面与被隐藏的桌面图标，并在向导末尾询问是否一并清理配置与缓存。";
      dataRow.style.display = "none";
    } else {
      descEl.textContent =
        "当前为免安装便携版：点击确认后将优雅停止后台守护、关闭开机自启并清除已保存凭据，同时自动打开程序所在目录，界面关闭后直接删除文件夹即可。";
      dataRow.style.display = "block";
    }
    if (dataDirDesc) {
      dataDirDesc.textContent = state.appDataDirDisplay
        ? `将清理 ${state.appDataDirDisplay}（绝不删除您自定义选择的外部壁纸文件夹）`
        : "不会删除您自定义选择的外部壁纸文件夹";
    }
    $("#uninstall-backdrop").classList.add("open");
  }

  function closeUninstallModal() {
    if (state.uninstalling) return;
    $("#uninstall-backdrop").classList.remove("open");
  }

  $("#open-uninstall-modal-btn").addEventListener("click", openUninstallModal);
  $("#uninstall-cancel-btn").addEventListener("click", closeUninstallModal);
  $("#uninstall-close-btn").addEventListener("click", closeUninstallModal);
  $("#uninstall-backdrop").addEventListener("click", (e) => {
    if (e.target === $("#uninstall-backdrop")) closeUninstallModal();
  });
  $("#uninstall-confirm-btn").addEventListener("click", async () => {
    if (state.uninstalling) return;
    state.uninstalling = true;
    const btn = $("#uninstall-confirm-btn");
    btn.disabled = true;
    btn.textContent = "正在清理...";
    const removeUserData = $("#uninstall-remove-data-toggle").checked;
    try {
      const res = await invoke("uninstall_app", { remove_user_data: removeUserData });
      showToast(res?.message || "正在完成卸载并退出...");
    } catch (err) {
      state.uninstalling = false;
      btn.disabled = false;
      btn.textContent =
        state.uninstallMode === "windows_installer" ? "启动卸载向导" : "确认卸载";
      showToast(`卸载未能完成：${err.message}`);
    }
  });

  // Periodic live health refresh while viewing Power tab
  setInterval(() => {
    if (state.activeView === "power" && state.daemonOnline) {
      refreshDaemonState();
    }
  }, 2500);

  // ==================== Bootstrap ====================
  async function bootstrap() {
    try {
      const data = await invoke("bootstrap");
      state.version = data.version || "0.7.4";
      state.platform = data.platform || "windows";
      state.isInstalledMode = Boolean(data.is_installed_mode);
      state.uninstallMode = data.uninstall_mode || "portable";
      state.appDataDirDisplay = data.app_data_dir_display || "";
      state.defaultManifestUrl = data.default_manifest_url || "";
      state.config = data.config;
      state.wallpapersDirDisplay = data.wallpapers_dir_display || "";
      state.wallpapersBytes = data.wallpapers_bytes || 0;
      state.isCustomWallpapersDir = Boolean(data.is_custom_wallpapers_dir);
      state.cacheBytes = data.cache_bytes || 0;
      state.cacheDirDisplay = data.cache_dir_display || "";
      state.hasSyncPassword = Boolean(data.has_sync_password);
      state.daemonOnline = Boolean(data.daemon_online);
      state.diagnostics = data.diagnostics || null;
      state.syncFormExpanded = !isWebDavConfigured();
      syncDraftFromSelectedDisplay();
      hydrateSyncFormInputs();
      hydrateUpdateManifestInput();
      hydrateDayNightTimeInputs();
      renderAll();

      if (state.config && !state.config.onboarding_completed) {
        openOnboarding(1);
      }

      // 每 24 小时最多自动按需检查一次远程更新（关闭窗口后零后台联网）
      const upd = state.config?.updates;
      const nowSecs = Math.floor(Date.now() / 1000);
      if (upd?.auto_check_on_open !== false && nowSecs - (upd?.last_checked_unix_secs || 0) >= 86400) {
        setTimeout(() => runUpdateCheck(false), 1200);
      }

      // 打开管理界面按需自动双向同步（10 分钟冷却防重复；关闭窗口零后台联网）
      const syncCfg = state.config?.sync;
      if (
        isWebDavReadyForAutoSync() &&
        syncCfg?.auto_sync_on_open !== false &&
        nowSecs - (syncCfg?.last_sync_unix_secs || 0) >= AUTO_SYNC_OPEN_COOLDOWN_SECS
      ) {
        setTimeout(() => runAutoSync("bidirectional"), 1600);
      }
    } catch (err) {
      showToast(`初始化管理界面失败：${err.message}`);
    }
  }

  bootstrap();
})();
