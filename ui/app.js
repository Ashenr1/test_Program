(() => {
  const tauri = window.__TAURI__;
  const isTauri = Boolean(tauri && tauri.core && tauri.core.invoke);

  const invoke = isTauri
    ? (cmd, args) => tauri.core.invoke(cmd, args)
    : async (cmd, args) => mockInvoke(cmd, args);

  const currentWin = isTauri && tauri.window ? tauri.window.getCurrentWindow() : null;

  // ─── State ────────────────────────────────────────────────────────────────
  let snapshot = null;
  let gameIcons = {};
  let processes = [];
  let cacheTargets = [];
  let selectedCaches = new Set(["temp", "steam_html", "dx_shader"]);
  let powerPlans = [];
  let procFilter = "all";
  let telemetryBusy = false;
  let snapshotBusy = false;
  let netProbeBusy = false;
  let currentTab = "dashboard";
  let lastNetProbe = null;
  let pendingWarnAction = null;
  let cancelWarnAction = null;
  let lastGamesGridSig = "";
  let lastPowerPlanSig = "";
  let lastStratOptsSig = "";
  let lastListFilesSig = "";

  const historyCpu = [];
  const historyGpu = [];
  const historyPing = [];
  const netHistory = new Map(); // id -> Array<number | null>
  const MAX_HIST = 24;
  const MAX_NET_HIST = 32;

  const NET_COLORS = ["#22d3ee", "#10b981", "#a78bfa", "#f59e0b", "#60a5fa", "#fb7185"];
  const BUILTIN_NET_IDS = new Set(["cloudflare", "google", "steam", "steamcommunity", "atlas"]);

  const RULE_TOOLTIPS = {
    eco: "Eco: понижает приоритет (Ниже среднего), включает EcoQoS и один раз сжимает память при старте игры",
    suspend: "Пауза: сжимает память и полностью замораживает процесс (0% CPU) до выхода из игры",
    whitelist: "Белый список: процесс никогда не трогается и не сжимается",
    none: "Без правила: обычная работа Windows (при снятии во время игры откатывается на лету)",
  };

  const CRITICAL_SUSPEND_PROCS = new Map([
    ["steam.exe", "Основной клиент Steam (сеть, VAC/античит, лобби, оверлей). Заморозка может оборвать связь в игре."],
    ["winws.exe", "Zapret (winws): заморозка остановит обработку пакетов и может сломать связь (YouTube/Discord)."],
    ["winws2.exe", "Zapret (winws2): заморозка остановит обработку пакетов и может сломать связь (YouTube/Discord)."],
    ["discord.exe", "Discord: голосовая связь и оверлей полностью зависнут до выхода из игры."],
    ["epicgameslauncher.exe", "Epic Games Launcher: онлайн-авторизация и облачные сохранения могут перестать отвечать."],
    ["battle.net.exe", "Battle.net: возможен обрыв сессии в играх Blizzard."],
    ["riotclientservices.exe", "Riot Client: может отключить связь или античит Vanguard."],
    ["eadesktop.exe", "EA App: возможен вылет игр EA при заморозке лаунчера."],
    ["upc.exe", "Ubisoft Connect: возможен вылет игр Ubisoft при заморозке лаунчера."],
    ["tgwsproxy.exe", "TgWsProxy: сетевой прокси полностью остановится на время игры."],
    ["tgwsproxy_windows.exe", "TgWsProxy: сетевой прокси полностью остановится на время игры."],
    ["dnstraywidget.exe", "DNS Tray Widget: может пропасть переключение DNS во время игры."],
    ["zerotier_desktop_ui.exe", "ZeroTier: виртуальная сеть может отвалиться."],
    ["atlas.exe", "Atlas: сетевое подключение прервётся на время игры."],
    ["atlas-network.exe", "Atlas Network: сетевой туннель прервётся и игра потеряет связь."],
    ["obs64.exe", "OBS Studio: запись или стрим полностью остановятся."],
  ]);

  const CRITICAL_ECO_PROCS = new Map([
    ["steam.exe", "Основной клиент Steam обслуживает оверлей, сеть и проверки античита — лучше оставить «—» или «Белый»."],
    ["winws.exe", "Ограничение CPU для Zapret может ухудшить стабильность связи с Discord/YouTube."],
    ["winws2.exe", "Ограничение CPU для Zapret может ухудшить стабильность связи с Discord/YouTube."],
    ["discord.exe", "В Eco-режиме голос в Discord может иногда заикаться при высокой нагрузке на CPU."],
    ["atlas.exe", "Ограничение CPU для Atlas может увеличить пинг или джиттер."],
    ["atlas-network.exe", "Ограничение CPU для сетевого туннеля Atlas может вызвать провалы пинга."],
  ]);

  const $ = (id) => document.getElementById(id);

  const PRIO_LABELS = {
    above_normal: "Выше среднего + без троттлинга",
    high: "Высокий + без троттлинга",
    none: "Только фон (античит-безопасно)",
  };

  // ─── Helpers ──────────────────────────────────────────────────────────────
  function formatMb(mb) {
    if (mb >= 1024) return `${(mb / 1024).toFixed(2)} ГБ`;
    return `${Number(mb || 0).toFixed(1)} МБ`;
  }

  function initialsOf(name) {
    const parts = (name || "?").trim().split(/[\s._-]+/).filter(Boolean);
    if (parts.length >= 2) return (parts[0][0] + parts[1][0]).toUpperCase();
    return (parts[0] || "G").slice(0, 2).toUpperCase();
  }

  function escapeHtml(s) {
    return String(s ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function toast(msg) {
    const box = $("toastContainer");
    const el = document.createElement("div");
    el.className = "toast";
    el.textContent = msg;
    box.appendChild(el);
    setTimeout(() => {
      el.style.opacity = "0";
      el.style.transition = "opacity 0.25s";
      setTimeout(() => el.remove(), 260);
    }, 2900);
  }

  function pushHist(arr, val) {
    arr.push(val);
    while (arr.length > MAX_HIST) arr.shift();
  }

  const lastSparkState = new Map();
  let lastNetSeries = null;
  let selectedNetId = null;

  function measureSvgBox(svg, fallbackW, fallbackH) {
    const rect = svg.getBoundingClientRect();
    const W = Math.max(120, Math.round(rect.width > 10 ? rect.width : fallbackW));
    const H = Math.max(fallbackH, Math.round(rect.height > 10 ? rect.height : fallbackH));
    svg.setAttribute("viewBox", `0 0 ${W} ${H}`);
    svg.dataset.lastSize = `${W}x${H}`;
    return { W, H };
  }

  function drawSparkline(svgId, values, color, maxVal) {
    const svg = $(svgId);
    if (!svg) return;
    lastSparkState.set(svgId, { values: values.slice(), color, maxVal });
    const { W, H } = measureSvgBox(svg, 180, 44);
    if (!values.length) {
      svg.innerHTML = `<line x1="0" y1="${H - 4}" x2="${W}" y2="${H - 4}" stroke="rgba(148,163,184,0.16)" stroke-width="1.5"/>`;
      return;
    }
    const peak = maxVal || Math.max(100, ...values, 1);
    const pts = values.map((v, i) => {
      const x = values.length === 1 ? W : (i / (values.length - 1)) * W;
      const clamped = Math.max(0, Math.min(peak, v));
      const y = H - 3 - (clamped / peak) * (H - 8);
      return [x, y];
    });
    const lineD = pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${x.toFixed(1)},${y.toFixed(1)}`).join(" ");
    const areaD = `${lineD} L${W},${H} L0,${H} Z`;
    const gid = `g_${svgId}`;
    svg.innerHTML = `
      <defs>
        <linearGradient id="${gid}" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stop-color="${color}" stop-opacity="0.32"/>
          <stop offset="100%" stop-color="${color}" stop-opacity="0.01"/>
        </linearGradient>
      </defs>
      <path d="${areaD}" fill="url(#${gid})"/>
      <path d="${lineD}" fill="none" stroke="${color}" stroke-width="2" stroke-linejoin="round" stroke-linecap="round"/>
    `;
  }

  function gameIconHtml(exe, name, small = false) {
    const url = gameIcons[exe.toLowerCase()];
    const cls = small ? "game-icon sm" : "game-icon";
    if (url) {
      return `<div class="${cls}"><img src="${url}" alt="" /></div>`;
    }
    return `<div class="${cls}">${escapeHtml(initialsOf(name))}</div>`;
  }

  function logClass(line) {
    if (line.includes("ВКЛ")) return "on";
    if (line.includes("ВЫКЛ")) return "off";
    if (line.includes("Очист") || line.includes("ОЗУ")) return "clean";
    return "";
  }

  // ─── Renderers ────────────────────────────────────────────────────────────
  function renderSnapshot() {
    if (!snapshot) return;
    const { active, active_game_name, active_game_exe, ram, config, running_games, logs, last_freed_mb, autostart_enabled } = snapshot;

    document.body.classList.toggle("game-active", Boolean(active));

    // Titlebar pill
    $("titleModeText").textContent = active ? `Игровой · ${active_game_name}` : "Ожидание";

    // Sidebar
    $("navGamesCount").textContent = String((config.games || []).length);
    $("sidebarHotkey").textContent = config.hotkey || "Ctrl+Alt+G";

    // Hero
    $("heroEyebrow").textContent = active
      ? "ИГРОВОЙ РЕЖИМ АКТИВЕН"
      : config.auto_detect
        ? "АВТОДЕТЕКТ АКТИВЕН"
        : "РУЧНОЙ РЕЖИМ";
    $("heroTitle").textContent = active ? active_game_name : "Обычный режим ожидания";
    $("heroSub").textContent = active
      ? "Фоновые программы ограничены, приоритеты и схема питания применены. При закрытии игры всё вернётся обратно."
      : `Запустите игру из списка — оптимизация включится автоматически. Хоткей: ${config.hotkey || "Ctrl+Alt+G"}.`;
    $("btnToggleIcon").textContent = active ? "⏹" : "▶";
    $("btnToggleLabel").textContent = active ? "Выключить Игровой режим" : "Включить Игровой режим";

    $("chipFreed").textContent = last_freed_mb ? `Сжато фона: ${last_freed_mb} МБ` : "Сжато фона: —";

    const liveKey = active_game_exe && running_games[active_game_exe]
      ? active_game_exe
      : Object.keys(running_games)[0];
    if (liveKey && running_games[liveKey]) {
      $("chipGamePrio").style.display = "inline-flex";
      $("chipGamePrio").textContent = `Приоритет (${liveKey}): ${running_games[liveKey].priority_name}`;
    } else {
      $("chipGamePrio").style.display = "none";
    }

    // RAM ring
    renderRam(ram, active);

    // Dashboard mini games
    const miniGames = $("dashGamesList");
    const games = config.games || [];
    if (!games.length) {
      miniGames.innerHTML = `<div class="empty-hint">Список игр пуст</div>`;
    } else {
      const sorted = [...games].sort((a, b) => {
        const ra = running_games[a.exe.toLowerCase()] ? 1 : 0;
        const rb = running_games[b.exe.toLowerCase()] ? 1 : 0;
        return rb - ra;
      });
      miniGames.innerHTML = sorted.slice(0, 5).map((g) => {
        const st = running_games[g.exe.toLowerCase()];
        return `
          <div class="mini-game-row">
            ${gameIconHtml(g.exe, g.name, true)}
            <div class="mini-game-info">
              <div class="mini-game-name">${escapeHtml(g.name)}</div>
              <div class="mini-game-exe">${escapeHtml(g.exe)}</div>
            </div>
            <span class="status-tag ${st ? "live" : "idle"}">${st ? `▶ ${escapeHtml(st.priority_name)}` : "не запущена"}</span>
          </div>
        `;
      }).join("");
    }

    // Games grid tab
    renderGamesGrid();

    // Logs (dashboard + settings)
    const logItems = logs || [];
    $("dashLogList").innerHTML = logItems.length
      ? logItems.slice(0, 7).map((l) => `<div class="log-line ${logClass(l)}">${escapeHtml(l)}</div>`).join("")
      : `<div class="empty-hint">Событий пока нет</div>`;
    $("logConsole").innerHTML = logItems.length
      ? logItems.map((l) => `<div class="log-line ${logClass(l)}">${escapeHtml(l)}</div>`).join("")
      : `<div class="empty-hint">Журнал пуст</div>`;
    $("logCountLabel").textContent = `${logItems.length} записей`;

    // Settings controls sync
    $("optAutoDetect").checked = Boolean(config.auto_detect);
    $("optTrimRam").checked = Boolean(config.trim_background_ram_on_enter);
    $("optCleanTemp").checked = Boolean(config.clean_temp_on_enter);
    $("optNotify").checked = Boolean(config.show_notifications);
    $("optAutoHideOnGame").checked = config.auto_hide_on_game !== false;
    $("optPurgeStandby").checked = Boolean(config.purge_standby_on_game);
    $("optPauseWsearch").checked = Boolean(config.pause_wsearch_on_game);
    $("optSuspendAmd").checked = Boolean(config.suspend_amdrsserv_on_game);
    $("optSuspendSearch").checked = Boolean(config.suspend_searchhost_on_game);
    $("optSuspendStore").checked = Boolean(config.suspend_winstore_on_game);
    $("optPauseGamingSvcs").checked = Boolean(config.pause_gamingservices_on_game);
    $("optAutostart").checked = Boolean(autostart_enabled);
    if ($("autostartDesc")) {
      const role = snapshot.is_admin ? "сейчас запущено от администратора" : "сейчас обычные права";
      $("autostartDesc").textContent = `Через Планировщик заданий (тихий старт с правами администратора без UAC) • ${role}`;
    }
    if (document.activeElement !== $("optHotkey")) {
      $("optHotkey").value = config.hotkey || "Ctrl+Alt+G";
    }
    syncPowerPlanSelect();
  }

  function renderRam(ram, active) {
    if (!ram) return;
    const pct = Math.max(0, Math.min(100, ram.percent || 0));
    const circ = 2 * Math.PI * 50;
    const fg = $("ramRingFg");
    fg.style.strokeDashoffset = String(circ * (1 - pct / 100));
    fg.style.stroke = active ? "var(--cyan)" : pct >= 85 ? "var(--red)" : pct >= 68 ? "var(--amber)" : "var(--emerald)";
    $("ramPctText").textContent = `${pct}%`;
    $("ramUsedText").textContent = `${ram.used_gb.toFixed(1)} / ${ram.total_gb.toFixed(1)} ГБ`;
    $("ramFreeText").textContent = `Свободно: ${ram.available_gb.toFixed(1)} ГБ`;
  }

  function renderGamesGrid() {
    if (!snapshot) return;
    const grid = $("gamesGrid");
    const games = snapshot.config.games || [];
    const running = snapshot.running_games || {};
    const sig = JSON.stringify({
      g: games.map((g) => [g.exe.toLowerCase(), g.name, g.priority_mode, Boolean(gameIcons[g.exe.toLowerCase()])]),
      r: Object.entries(running).map(([k, v]) => [k, v.priority_name]).sort(),
    });
    if (sig === lastGamesGridSig) return;
    // Не закрываем открытый select приоритета во время фонового опроса
    if (grid.contains(document.activeElement) && document.activeElement.tagName === "SELECT") {
      return;
    }
    lastGamesGridSig = sig;
    if (!games.length) {
      grid.innerHTML = `<div class="card empty-hint" style="grid-column:1/-1">Добавьте первую игру через кнопки справа сверху.</div>`;
      return;
    }
    grid.innerHTML = games.map((g) => {
      const exeL = g.exe.toLowerCase();
      const st = running[exeL];
      const pm = ["above_normal", "high", "none"].includes(g.priority_mode) ? g.priority_mode : "above_normal";
      return `
        <div class="game-card ${st ? "running" : ""}">
          <div class="game-card-top">
            ${gameIconHtml(g.exe, g.name)}
            <div class="game-meta">
              <div class="game-title">${escapeHtml(g.name)}</div>
              <div class="game-exe">${escapeHtml(g.exe)}</div>
            </div>
            <span class="status-tag ${st ? "live" : "idle"}">${st ? `▶ ${escapeHtml(st.priority_name)}` : "офлайн"}</span>
          </div>
          <div class="game-card-bottom">
            <select class="select-input" data-game-prio="${escapeHtml(exeL)}">
              ${Object.entries(PRIO_LABELS).map(([k, lbl]) => `<option value="${k}" ${k === pm ? "selected" : ""}>${lbl}</option>`).join("")}
            </select>
            <button class="icon-trash-btn" data-game-del="${escapeHtml(exeL)}" title="Удалить из списка">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M3 6h18"/><path d="M8 6V4h8v2"/><path d="M19 6l-1 14H6L5 6"/></svg>
            </button>
          </div>
        </div>
      `;
    }).join("");

    grid.querySelectorAll("[data-game-prio]").forEach((sel) => {
      sel.addEventListener("change", () => {
        const exe = sel.dataset.gamePrio;
        const cfg = structuredClone(snapshot.config);
        const item = cfg.games.find((x) => x.exe.toLowerCase() === exe);
        if (item) {
          item.priority_mode = sel.value;
          const extra = sel.value === "high"
            ? " (осторожно: при 100% CPU может давать задержки ввода)"
            : "";
          saveCfg(cfg, `Приоритет для ${item.name} обновлён${extra}`);
        }
      });
    });

    grid.querySelectorAll("[data-game-del]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const exe = btn.dataset.gameDel;
        const cfg = structuredClone(snapshot.config);
        cfg.games = cfg.games.filter((x) => x.exe.toLowerCase() !== exe);
        saveCfg(cfg, `Игра ${exe} удалена`);
      });
    });
  }

  const QUICK_HEAVY_APPS = [
    { exe: "steamwebhelper.exe", label: "Steam WebHelper", hint: "Оверлей/веб-страницы Steam" },
    { exe: "discord.exe", label: "Discord", hint: "Осторожно: Пауза отключит голос" },
    { exe: "chrome.exe", label: "Google Chrome", hint: "Фоновые вкладки браузера" },
  ];

  function applyBackgroundRuleChange(exe, rule, prevRule) {
    if (rule === prevRule) return;
    const applyRule = () => {
      const cfg = structuredClone(snapshot.config);
      for (const k of ["eco", "suspend", "whitelist"]) {
        cfg.background_rules[k] = (cfg.background_rules[k] || []).filter((x) => x.toLowerCase() !== exe);
      }
      if (rule !== "none") cfg.background_rules[rule].push(exe);
      let msg = "";
      if (snapshot.active) {
        if (rule === "none" || rule === "whitelist") {
          msg = prevRule === "suspend"
            ? `${exe} разморожен на лету`
            : `${exe}: правило снято на лету`;
        } else {
          msg = `${exe} → ${rule === "eco" ? "Eco" : "Пауза"} (на лету)`;
        }
      }
      saveCfg(cfg, msg);
    };

    const warn = getRuleWarning(exe, rule);
    if (warn) {
      openWarningModal(warn.title, warn.body, applyRule);
    } else {
      applyRule();
    }
  }

  function renderQuickHeavyApps(eco, susp, wl, runningMap) {
    const host = $("quickHeavyApps");
    if (!host) return;
    host.innerHTML = QUICK_HEAVY_APPS.map((item) => {
      const rule = susp.has(item.exe) ? "suspend" : eco.has(item.exe) ? "eco" : wl.has(item.exe) ? "whitelist" : "none";
      const ram = runningMap.get(item.exe)?.ram_mb || 0;
      return `
        <div class="quick-heavy-item">
          <div class="quick-heavy-meta">
            <div class="quick-heavy-title">
              <span>${escapeHtml(item.label)}</span>
              <span class="quick-heavy-ram">${ram > 0 ? formatMb(ram) : "не запущен"}</span>
            </div>
            <div class="quick-heavy-sub">${escapeHtml(item.exe)} • ${escapeHtml(item.hint)}</div>
          </div>
          <div class="rule-seg">
            <button class="seg-btn ${rule === "eco" ? "active-eco" : ""}" title="${RULE_TOOLTIPS.eco}" data-qproc="${escapeHtml(item.exe)}" data-qrule="eco" data-qprev="${rule}">Eco</button>
            <button class="seg-btn ${rule === "suspend" ? "active-suspend" : ""}" title="${RULE_TOOLTIPS.suspend}" data-qproc="${escapeHtml(item.exe)}" data-qrule="suspend" data-qprev="${rule}">Пауза</button>
            <button class="seg-btn ${rule === "whitelist" ? "active-whitelist" : ""}" title="${RULE_TOOLTIPS.whitelist}" data-qproc="${escapeHtml(item.exe)}" data-qrule="whitelist" data-qprev="${rule}">Белый</button>
            <button class="seg-btn ${rule === "none" ? "active-none" : ""}" title="${RULE_TOOLTIPS.none}" data-qproc="${escapeHtml(item.exe)}" data-qrule="none" data-qprev="${rule}">—</button>
          </div>
        </div>
      `;
    }).join("");

    host.querySelectorAll(".seg-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        applyBackgroundRuleChange(btn.dataset.qproc, btn.dataset.qrule, btn.dataset.qprev);
      });
    });
  }

  function renderProcesses() {
    if (!snapshot) return;
    const rules = snapshot.config.background_rules || { eco: [], suspend: [], whitelist: [] };
    const eco = new Set(rules.eco || []);
    const susp = new Set(rules.suspend || []);
    const wl = new Set(rules.whitelist || []);
    const q = $("procSearch").value.trim().toLowerCase();

    const runningMap = new Map(processes.map((p) => [p.exe.toLowerCase(), p]));
    renderQuickHeavyApps(eco, susp, wl, runningMap);
    const rowsMap = new Map();

    for (const exe of new Set([...eco, ...susp, ...wl])) {
      rowsMap.set(exe, { exe, ram_mb: runningMap.get(exe)?.ram_mb || 0 });
    }
    for (const p of processes.slice(0, 60)) {
      if (!rowsMap.has(p.exe)) rowsMap.set(p.exe, { exe: p.exe, ram_mb: p.ram_mb });
    }

    let rows = [...rowsMap.values()].map((r) => ({
      ...r,
      rule: susp.has(r.exe) ? "suspend" : eco.has(r.exe) ? "eco" : wl.has(r.exe) ? "whitelist" : "none",
    }));

    if (q) rows = rows.filter((r) => r.exe.includes(q));
    if (procFilter === "ruled") rows = rows.filter((r) => r.rule !== "none");
    else if (procFilter !== "all") rows = rows.filter((r) => r.rule === procFilter);

    rows.sort((a, b) => b.ram_mb - a.ram_mb || (a.rule !== "none" ? -1 : 1));
    const maxRam = Math.max(100, ...rows.map((r) => r.ram_mb));

    const container = $("procList");
    if (!rows.length) {
      container.innerHTML = `<div class="empty-hint">Процессы не найдены</div>`;
      return;
    }

    container.innerHTML = rows.map((r) => {
      const pct = Math.min(100, (r.ram_mb / maxRam) * 100);
      return `
        <div class="proc-row">
          <div class="proc-name">${escapeHtml(r.exe)}</div>
          <div class="ram-bar-cell">
            <span class="ram-bar-val">${r.ram_mb > 0 ? formatMb(r.ram_mb) : "не запущен"}</span>
            <div class="ram-bar-track"><div class="ram-bar-fill" style="width:${pct.toFixed(1)}%"></div></div>
          </div>
          <div class="rule-seg">
            <button class="seg-btn ${r.rule === "eco" ? "active-eco" : ""}" title="${RULE_TOOLTIPS.eco}" data-proc="${escapeHtml(r.exe)}" data-rule="eco">Eco</button>
            <button class="seg-btn ${r.rule === "suspend" ? "active-suspend" : ""}" title="${RULE_TOOLTIPS.suspend}" data-proc="${escapeHtml(r.exe)}" data-rule="suspend">Пауза</button>
            <button class="seg-btn ${r.rule === "whitelist" ? "active-whitelist" : ""}" title="${RULE_TOOLTIPS.whitelist}" data-proc="${escapeHtml(r.exe)}" data-rule="whitelist">Белый</button>
            <button class="seg-btn ${r.rule === "none" ? "active-none" : ""}" title="${RULE_TOOLTIPS.none}" data-proc="${escapeHtml(r.exe)}" data-rule="none">—</button>
          </div>
        </div>
      `;
    }).join("");

    container.querySelectorAll(".seg-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        const exe = btn.dataset.proc;
        const rule = btn.dataset.rule;
        const prevRule = rows.find((r) => r.exe === exe)?.rule || "none";
        applyBackgroundRuleChange(exe, rule, prevRule);
      });
    });
  }

  function getRuleWarning(exe, rule) {
    const exeL = exe.toLowerCase();
    const isActiveGame = snapshot?.active && snapshot?.active_game_exe === exeL;
    const isTrackedGame = (snapshot?.config?.games || []).some((g) => g.exe.toLowerCase() === exeL);

    if (rule === "suspend") {
      if (isActiveGame || isTrackedGame) {
        return {
          title: "Опасно: заморозка игры",
          body: `Процесс <strong>${escapeHtml(exe)}</strong> — это ${isActiveGame ? "текущая активная игра" : "игра из твоего списка"}. Если поставить его на «Паузу», он полностью зависнет.`,
        };
      }
      if (CRITICAL_SUSPEND_PROCS.has(exeL)) {
        return {
          title: "Не рекомендуется: Пауза для важного процесса",
          body: `<strong>${escapeHtml(exe)}</strong>: ${escapeHtml(CRITICAL_SUSPEND_PROCS.get(exeL))}`,
        };
      }
    } else if (rule === "eco") {
      if (isActiveGame) {
        return {
          title: "Не рекомендуется: Eco для активной игры",
          body: `Процесс <strong>${escapeHtml(exe)}</strong> — текущая запущенная игра. В Eco-режиме её производительность сильно упадёт.`,
        };
      }
      if (CRITICAL_ECO_PROCS.has(exeL)) {
        return {
          title: "Обратите внимание: Eco-режим",
          body: `<strong>${escapeHtml(exe)}</strong>: ${escapeHtml(CRITICAL_ECO_PROCS.get(exeL))}`,
        };
      }
    }
    return null;
  }

  function openWarningModal(title, htmlBody, onConfirm, onCancel = null) {
    $("warnTitle").textContent = title;
    $("warnBody").innerHTML = htmlBody;
    pendingWarnAction = onConfirm;
    cancelWarnAction = onCancel;
    $("warningModal").classList.add("open");
  }

  function closeWarningModal() {
    pendingWarnAction = null;
    cancelWarnAction = null;
    $("warningModal").classList.remove("open");
  }

  // ─── Network Tab ──────────────────────────────────────────────────────────
  function pushNetSample(id, val) {
    if (!netHistory.has(id)) netHistory.set(id, []);
    const arr = netHistory.get(id);
    arr.push(val == null ? null : val);
    while (arr.length > MAX_NET_HIST) arr.shift();
  }

  function calcNetStats(samples) {
    if (!samples || !samples.length) return { min: null, max: null, avg: null, jitter: null, loss: 0 };
    const valid = samples.filter((v) => v != null);
    const loss = Math.round(((samples.length - valid.length) / samples.length) * 100);
    if (!valid.length) return { min: null, max: null, avg: null, jitter: null, loss };
    const min = Math.min(...valid);
    const max = Math.max(...valid);
    const avg = Math.round(valid.reduce((a, b) => a + b, 0) / valid.length);
    let diffs = 0;
    let cnt = 0;
    for (let i = 1; i < valid.length; i++) {
      diffs += Math.abs(valid[i] - valid[i - 1]);
      cnt++;
    }
    const jitter = cnt ? Math.round(diffs / cnt) : 0;
    return { min, max, avg, jitter, loss };
  }

  function rttColor(ms) {
    if (ms == null) return "var(--red)";
    if (ms < 65) return "var(--emerald)";
    if (ms < 120) return "var(--amber)";
    return "var(--red)";
  }

  async function probeNetwork() {
    if (netProbeBusy) return false;
    netProbeBusy = true;
    try {
      const res = await invoke("probe_network");
      if (!res) return false;
      lastNetProbe = res;
      for (const item of res.items || []) {
        pushNetSample(item.id, item.ping_ms);
      }
      if (res.atlas?.running && res.atlas?.connected) {
        pushNetSample("atlas", res.atlas.ping_ms);
      }
      renderNetwork();
      return true;
    } finally {
      netProbeBusy = false;
    }
  }

  function renderNetwork() {
    const grid = $("netCardsGrid");
    if (!grid) return;
    if (!lastNetProbe) {
      grid.innerHTML = `<div class="card empty-hint" style="grid-column:1/-1">Замеряю пинг...</div>`;
      return;
    }

    const series = [];
    const cardsHtml = [];

    const curPing = snapshot?.config?.ping_target || [];
    const curPingHost = curPing[0] || "1.1.1.1";
    const curPingPort = Number(curPing[1] || 443);

    (lastNetProbe.items || []).forEach((item, idx) => {
      const color = NET_COLORS[idx % NET_COLORS.length];
      const samples = netHistory.get(item.id) || [];
      const st = calcNetStats(samples);
      series.push({ id: item.id, label: item.label, color, samples });
      const canDel = !BUILTIN_NET_IDS.has(item.id);
      const isMain = item.host === curPingHost && Number(item.port) === curPingPort;
      const isSel = selectedNetId === item.id;
      cardsHtml.push(`
        <div class="net-card${isSel ? " selected" : ""}" data-net-select="${escapeHtml(item.id)}" style="--net-color:${color}" title="Кликните, чтобы показать только этот график">
          <div class="net-card-head">
            <div style="min-width:0">
              <div class="net-card-title">${escapeHtml(item.label)}</div>
              <div class="net-card-host">${escapeHtml(item.host)}:${item.port}</div>
            </div>
            <div class="net-card-btns">
              <button class="net-pin-btn ${isMain ? "active" : ""}" title="${isMain ? "Используется на вкладке Обзор" : "Сделать основным для карточки Пинг на Обзоре"}" data-net-pin-host="${escapeHtml(item.host)}" data-net-pin-port="${item.port}">${isMain ? "★" : "☆"}</button>
              ${canDel ? `<button class="net-del-btn" title="Удалить" data-net-del="${escapeHtml(item.id)}">×</button>` : ""}
            </div>
          </div>
          <div class="net-card-rtt" style="color:${rttColor(item.ping_ms)}">
            ${item.ping_ms == null ? "таймаут" : `${item.ping_ms} мс`}
          </div>
          <div class="net-card-stats">
            <span>Мин: <b>${st.min ?? "—"}</b></span>
            <span>Ср: <b>${st.avg ?? "—"}</b></span>
            <span>Джиттер: <b>${st.jitter != null ? `${st.jitter} мс` : "—"}</b></span>
            <span>Потери: <b style="color:${st.loss > 0 ? "var(--red)" : "var(--text-dim)"}">${st.loss}%</b></span>
          </div>
        </div>
      `);
    });

    // Atlas card
    const atlas = lastNetProbe.atlas || {};
    const atlasColor = "#f472b6";
    const atlasSamples = netHistory.get("atlas") || [];
    const ast = calcNetStats(atlasSamples);
    if (atlas.running && atlas.connected) {
      series.push({ id: "atlas", label: "Atlas", color: atlasColor, samples: atlasSamples });
    }
    const atlasRttText = !atlas.running
      ? "выключен"
      : !atlas.connected
        ? "нет связи"
        : atlas.ping_ms == null
          ? "таймаут"
          : `${atlas.ping_ms} мс`;
    const atlasRttCol = !atlas.running ? "var(--text-faint)" : !atlas.connected ? "var(--amber)" : rttColor(atlas.ping_ms);
    const atlasSel = selectedNetId === "atlas";
    cardsHtml.push(`
      <div class="net-card${atlasSel ? " selected" : ""}" data-net-select="atlas" style="--net-color:${atlasColor}" title="Кликните, чтобы показать только этот график">
        <div class="net-card-head">
          <div style="min-width:0">
            <div class="net-card-title">Atlas (авто)</div>
            <div class="net-card-host">${escapeHtml(atlas.host || "ожидание туннеля")}</div>
          </div>
        </div>
        <div class="net-card-rtt" style="color:${atlasRttCol}">${atlasRttText}</div>
        <div class="net-card-stats">
          <span>Мин: <b>${ast.min ?? "—"}</b></span>
          <span>Ср: <b>${ast.avg ?? "—"}</b></span>
          <span>Джиттер: <b>${ast.jitter != null ? `${ast.jitter} мс` : "—"}</b></span>
          <span>Потери: <b>${ast.loss}%</b></span>
        </div>
      </div>
    `);

    grid.innerHTML = cardsHtml.join("");
    grid.querySelectorAll("[data-net-select]").forEach((card) => {
      card.addEventListener("click", (e) => {
        if (e.target.closest("button")) return;
        const id = card.dataset.netSelect;
        selectedNetId = selectedNetId === id ? null : id;
        renderNetwork();
      });
    });
    grid.querySelectorAll("[data-net-pin-host]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const host = btn.dataset.netPinHost;
        const port = Number(btn.dataset.netPinPort) || 443;
        const cfg = structuredClone(snapshot.config);
        cfg.ping_target = [host, port];
        saveCfg(cfg, `Пинг на «Обзоре»: ${host}:${port}`).then(() => renderNetwork());
      });
    });
    grid.querySelectorAll("[data-net-del]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.netDel;
        const cfg = structuredClone(snapshot.config);
        cfg.network_targets = (cfg.network_targets || []).filter((t) => t.id !== id);
        netHistory.delete(id);
        saveCfg(cfg, "Сервер удалён").then(() => probeNetwork());
      });
    });

    renderNetChart(series);
  }

  function renderNetChart(series) {
    const svg = $("netChartSvg");
    const legend = $("netLegend");
    if (!svg || !legend) return;
    lastNetSeries = series;

    if (selectedNetId && !series.some((s) => s.id === selectedNetId)) {
      selectedNetId = null;
    }

    legend.innerHTML = series
      .map((s) => {
        const cls = selectedNetId
          ? (selectedNetId === s.id ? "net-legend-item active" : "net-legend-item dimmed")
          : "net-legend-item";
        return `<button type="button" class="${cls}" data-net-legend="${escapeHtml(s.id)}" title="${selectedNetId === s.id ? "Показать все графики" : "Показать только этот график"}"><i class="net-legend-swatch" style="background:${s.color}"></i>${escapeHtml(s.label)}</button>`;
      })
      .join("");
    legend.querySelectorAll("[data-net-legend]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const id = btn.dataset.netLegend;
        selectedNetId = selectedNetId === id ? null : id;
        renderNetwork();
      });
    });

    const visibleSeries = selectedNetId ? series.filter((s) => s.id === selectedNetId) : series;

    const { W, H } = measureSvgBox(svg, 760, 205);
    const padL = 38;
    const padR = 12;
    const padT = 14;
    const padB = 18;
    const innerW = W - padL - padR;
    const innerH = H - padT - padB;

    const allVals = visibleSeries.flatMap((s) => s.samples.filter((v) => v != null));
    const maxVal = Math.max(
      selectedNetId ? 20 : 80,
      Math.ceil((Math.max(selectedNetId ? 10 : 40, ...allVals) * 1.15) / 20) * 20
    );

    let out = "";
    for (let g = 0; g <= 4; g++) {
      const y = padT + (innerH * g) / 4;
      const lbl = Math.round(maxVal * (1 - g / 4));
      out += `<line x1="${padL}" y1="${y.toFixed(1)}" x2="${W - padR}" y2="${y.toFixed(1)}" stroke="rgba(148,163,184,0.12)" stroke-width="1"/>`;
      out += `<text x="${padL - 6}" y="${(y + 4).toFixed(1)}" text-anchor="end" fill="#61748a" font-size="10.5" font-family="Consolas,monospace">${lbl}</text>`;
    }

    for (const s of visibleSeries) {
      const n = s.samples.length;
      if (!n) continue;
      let d = "";
      let penDown = false;
      for (let i = 0; i < n; i++) {
        const v = s.samples[i];
        if (v == null) {
          penDown = false;
          continue;
        }
        const x = n === 1 ? padL + innerW : padL + (i / (n - 1)) * innerW;
        const y = padT + innerH - (Math.min(maxVal, Math.max(0, v)) / maxVal) * innerH;
        d += `${penDown ? "L" : "M"}${x.toFixed(1)},${y.toFixed(1)} `;
        penDown = true;
      }
      if (d) {
        out += `<path d="${d}" fill="none" stroke="${s.color}" stroke-width="2.1" stroke-linejoin="round" stroke-linecap="round" opacity="0.92"/>`;
      }
    }

    svg.innerHTML = out;
  }

  function renderCaches() {
    const list = $("cachesList");
    const maxMb = Math.max(10, ...cacheTargets.map((t) => t.size_mb || 0));
    list.innerHTML = cacheTargets.map((t) => {
      const checked = selectedCaches.has(t.key);
      const pct = Math.min(100, ((t.size_mb || 0) / maxMb) * 100);
      return `
        <label class="cache-card">
          <input type="checkbox" data-cache-key="${escapeHtml(t.key)}" ${checked ? "checked" : ""} />
          <div class="cache-info">
            <div class="cache-title">${escapeHtml(t.title)}</div>
            <div class="cache-desc">${escapeHtml(t.desc)}</div>
            <div class="cache-bar-track"><div class="cache-bar-fill" style="width:${pct.toFixed(1)}%"></div></div>
          </div>
          <div class="cache-size">${formatMb(t.size_mb)}</div>
        </label>
      `;
    }).join("");

    list.querySelectorAll("[data-cache-key]").forEach((cb) => {
      cb.addEventListener("change", () => {
        if (cb.checked) selectedCaches.add(cb.dataset.cacheKey);
        else selectedCaches.delete(cb.dataset.cacheKey);
        updateCacheTotal();
      });
    });
    updateCacheTotal();
  }

  function updateCacheTotal() {
    const total = cacheTargets
      .filter((t) => selectedCaches.has(t.key))
      .reduce((acc, t) => acc + (t.size_mb || 0), 0);
    $("cacheTotalText").textContent = formatMb(total);
  }

  function syncPowerPlanSelect() {
    const sel = $("optPowerPlan");
    if (!sel || !powerPlans.length || !snapshot) return;
    const saved = snapshot.config.power_plan_on_game || "";
    const hasSaved = !saved || powerPlans.some((p) => p.guid === saved);
    const sig = JSON.stringify({ saved, hasSaved, plans: powerPlans.map((p) => [p.guid, p.name]) });
    if (sig === lastPowerPlanSig) return;
    if (document.activeElement === sel) return;
    lastPowerPlanSig = sig;
    const opts = [{ guid: "", name: "Не менять (оставить текущую)" }, ...powerPlans];
    if (!hasSaved) {
      opts.push({ guid: saved, name: `⚠ Схема не найдена (${saved.slice(0, 8)}…)` });
    }
    sel.innerHTML = opts
      .map((p) => `<option value="${escapeHtml(p.guid)}" ${p.guid === saved ? "selected" : ""}>${escapeHtml(p.name)}</option>`)
      .join("");
  }

  // ─── Actions ──────────────────────────────────────────────────────────────
  async function loadSnapshot() {
    if (snapshotBusy) return;
    snapshotBusy = true;
    try {
      snapshot = await invoke("get_snapshot");
      renderSnapshot();
      renderProcesses();
    } finally {
      snapshotBusy = false;
    }
  }

  async function saveCfg(cfg, msg) {
    snapshot = await invoke("save_config", { cfg });
    renderSnapshot();
    renderProcesses();
    if (msg) toast(msg);
  }

  async function loadIcons() {
    try {
      const icons = await invoke("load_game_icons");
      gameIcons = { ...gameIcons, ...(icons || {}) };
      renderSnapshot();
    } catch (_) {}
  }

  async function loadProcesses() {
    try {
      processes = await invoke("get_grouped_processes");
      renderProcesses();
      renderPickerList();
    } catch (_) {}
  }

  async function loadCaches() {
    try {
      cacheTargets = await invoke("get_cache_targets");
      renderCaches();
    } catch (_) {}
  }

  async function loadPowerPlans() {
    try {
      const res = await invoke("list_power_plans");
      powerPlans = res.plans || [];
      syncPowerPlanSelect();
    } catch (_) {}
  }

  async function pollTelemetry() {
    if (telemetryBusy) return;
    telemetryBusy = true;
    try {
      const t = await invoke("get_telemetry");
      if (!t) return;

      renderRam(t.ram, snapshot?.active);
      $("chipRamHw").textContent = `Память: ${t.ram_hw?.label || "—"}`;

      const cpuColor = t.cpu >= 85 ? "#ef4444" : t.cpu >= 60 ? "#f59e0b" : "#10b981";
      $("metricCpu").textContent = `${t.cpu}%`;
      $("metricCpu").style.color = cpuColor;
      pushHist(historyCpu, t.cpu);
      drawSparkline("sparkCpu", historyCpu, cpuColor, 100);

      if (t.gpu == null) {
        $("metricGpu").textContent = "—";
        $("metricGpu").style.color = "var(--text-faint)";
      } else {
        const gpuColor = t.gpu >= 90 ? "#ef4444" : t.gpu >= 70 ? "#f59e0b" : "#22d3ee";
        $("metricGpu").textContent = `${t.gpu}%`;
        $("metricGpu").style.color = gpuColor;
        pushHist(historyGpu, t.gpu);
        drawSparkline("sparkGpu", historyGpu, gpuColor, 100);
      }

      $("metricPingLabel").textContent = `Пинг (${t.ping_host})`;
      if (t.ping_ms == null) {
        $("metricPing").textContent = "таймаут";
        $("metricPing").style.color = "#ef4444";
      } else {
        const pColor = t.ping_ms < 65 ? "#10b981" : t.ping_ms < 120 ? "#f59e0b" : "#ef4444";
        $("metricPing").textContent = `${t.ping_ms} мс`;
        $("metricPing").style.color = pColor;
        pushHist(historyPing, t.ping_ms);
        drawSparkline("sparkPing", historyPing, pColor, Math.max(120, ...historyPing));
      }

      const atlas = t.atlas;
      if (!atlas?.running) $("metricAtlasFoot").textContent = "Atlas: выкл";
      else if (!atlas.connected) $("metricAtlasFoot").textContent = "Atlas: нет подключения";
      else if (atlas.ping_ms == null) $("metricAtlasFoot").textContent = "Atlas: таймаут";
      else $("metricAtlasFoot").textContent = `Atlas: ${atlas.ping_ms} мс`;
    } finally {
      telemetryBusy = false;
    }
  }

  function addGame(exeName, displayName, exePath) {
    const exeL = exeName.trim().toLowerCase();
    const cfg = structuredClone(snapshot.config);
    if (cfg.games.some((g) => g.exe.toLowerCase() === exeL)) {
      toast(`${exeName} уже есть в списке`);
      return;
    }
    const entry = { exe: exeL, name: displayName || exeL.replace(/\.exe$/i, ""), priority_mode: "above_normal" };
    if (exePath) entry.exe_path = exePath;
    cfg.games.push(entry);
    saveCfg(cfg, `Добавлена игра: ${entry.name}`).then(() => loadIcons());
  }

  function renderPickerList() {
    const q = $("pickerSearch").value.trim().toLowerCase();
    const filtered = processes.filter((p) => !q || p.exe.includes(q)).slice(0, 80);
    $("pickerList").innerHTML = filtered.length
      ? filtered.map((p) => `
          <div class="picker-row" data-pick="${escapeHtml(p.display_name)}" data-pick-path="${escapeHtml(p.exe_path || "")}">
            <span>${escapeHtml(p.display_name)}</span>
            <span>${formatMb(p.ram_mb)}</span>
          </div>
        `).join("")
      : `<div class="empty-hint">Нет подходящих процессов</div>`;
    $("pickerList").querySelectorAll(".picker-row").forEach((row) => {
      row.addEventListener("click", () => {
        const name = row.dataset.pick;
        const exePath = row.dataset.pickPath || "";
        addGame(name, name.replace(/\.exe$/i, ""), exePath);
        $("pickerModal").classList.remove("open");
      });
    });
  }

  function switchTab(tab) {
    currentTab = tab;
    document.querySelectorAll(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.tab === tab));
    document.querySelectorAll(".tab-panel").forEach((p) => p.classList.toggle("active", p.id === `tab-${tab}`));
    if (tab === "processes") loadProcesses();
    if (tab === "network") probeNetwork();
    if (tab === "tools") loadToolsStatus(true);
    if (tab === "caches") loadCaches();
    if (tab === "settings") loadPowerPlans();
  }

  // ─── Zapret & TG WS Proxy Tab ─────────────────────────────────────────────
  let toolsBusy = false;
  let toolActionBusy = false;
  let autotestBusy = false;
  let lastToolsStatus = null;

  function setToolButtonsDisabled(disabled) {
    for (const id of [
      "btnStartZapret",
      "btnStopZapret",
      "btnRestartZapret",
      "btnStartTgws",
      "btnStopTgws",
      "btnRestartTgws",
      "btnRepairTools",
    ]) {
      const el = $(id);
      if (el) el.disabled = disabled;
    }
  }

  async function loadToolsStatus(forceProbe = false) {
    if (toolsBusy) return;
    toolsBusy = true;
    try {
      const st = await invoke("get_tools_status", { forceProbe: Boolean(forceProbe) });
      if (!st) return;
      lastToolsStatus = st;
      renderToolsStatus(st);
    } finally {
      toolsBusy = false;
    }
  }

  function renderHttpsChip(el, name, check, fallbackMs) {
    if (check && typeof check === "object") {
      if (check.ok) {
        const msTxt = check.latency_ms != null ? `${check.latency_ms} мс` : "OK";
        const codeTxt = check.status_code ? ` (${check.status_code})` : "";
        el.textContent = `${name}: ${msTxt}${codeTxt}`;
        el.style.color = rttColor(check.latency_ms);
        el.title = check.detail || "HTTPS доступен";
      } else {
        el.textContent = `${name}: ${check.detail || "недоступен"}`;
        el.style.color = "var(--rose)";
        el.title = check.detail || "Нет HTTPS-ответа (возможна блокировка DPI)";
      }
      return;
    }
    el.textContent = fallbackMs != null ? `${name}: ${fallbackMs} мс` : `${name}: таймаут`;
    el.style.color = rttColor(fallbackMs);
  }

  function renderToolsStatus(st) {
    const toolsCfg = snapshot?.config?.tools || {};

    // Zapret
    const z = st.zapret;
    $("cardZapret").classList.toggle("online", Boolean(z.running));
    const zTag = $("zapretStatusTag");
    zTag.textContent = z.running ? "Работает" : "Остановлен";
    zTag.className = `status-tag ${z.running ? "ok" : "idle"}`;
    $("zapretExeSub").textContent = z.exe_name || "winws.exe / служба zapret";
    $("zapretPid").textContent = z.pid ?? "—";
    $("zapretRam").textContent = z.running
      ? (z.ram_mb > 0 ? formatMb(z.ram_mb) : "админ")
      : "—";
    const svcEl = $("zapretSvc");
    const svcFull = z.service_status
      ? (st.zapret_service_name ? `${st.zapret_service_name}: ${z.service_status}` : z.service_status)
      : "нет службы";
    svcEl.textContent = z.service_status || "нет службы";
    svcEl.title = svcFull;
    $("zapretWl").textContent = z.whitelisted ? "Защищён" : "Не защищён";
    $("zapretWl").style.color = z.whitelisted ? "var(--emerald)" : "var(--amber)";
    if (document.activeElement !== $("zapretPathInput")) {
      $("zapretPathInput").value = toolsCfg.zapret_path || "";
    }

    renderHttpsChip($("toolPingYt"), "YouTube", st.youtube_check, st.youtube_ping_ms);
    renderHttpsChip($("toolPingDc"), "Discord", st.discord_check, st.discord_ping_ms);

    const activeStratEl = $("toolZapretStrategy");
    const activeStrat = (st.zapret_active_strategy || "").trim();
    if (activeStrat) {
      activeStratEl.style.display = "inline-flex";
      activeStratEl.textContent = `Стратегия: ${activeStrat}`;
      activeStratEl.style.color = z.running ? "var(--emerald)" : "var(--text-faint)";
      activeStratEl.title = st.zapret_service_name
        ? `Активная стратегия службы ${st.zapret_service_name}`
        : "Активная стратегия Zapret";
    } else {
      activeStratEl.style.display = "none";
    }

    const wdEl = $("toolWinDivert");
    const wd = st.windivert_status || "";
    if (!wd) {
      wdEl.textContent = "WinDivert: не активен";
      wdEl.style.color = "var(--text-dim)";
    } else if (wd === "RUNNING") {
      wdEl.textContent = "WinDivert: RUNNING";
      wdEl.style.color = "var(--emerald)";
    } else if (wd === "STOP_PENDING") {
      wdEl.textContent = "WinDivert: выгружается";
      wdEl.style.color = "var(--amber)";
    } else {
      wdEl.textContent = `WinDivert: ${wd}`;
      wdEl.style.color = "var(--text-faint)";
    }

    $("zapretRawWarn").style.display = st.zapret_is_raw_exe ? "block" : "none";

    const strategies = Array.isArray(st.zapret_strategies) ? st.zapret_strategies : [];
    const listsDir = st.zapret_lists_dir || "";
    const stratRow = $("zapretStrategyRow");
    const stratSel = $("zapretStrategySelect");
    const listsBtn = $("btnOpenZapretLists");
    listsBtn.style.display = listsDir ? "inline-flex" : "none";
    listsBtn.dataset.listsDir = listsDir;
    if (strategies.length > 0 || listsDir) {
      stratRow.style.display = "flex";
      const curPath = (toolsCfg.zapret_path || "").toLowerCase();
      const optsSig = JSON.stringify({ strategies, curPath });
      if (optsSig !== lastStratOptsSig) {
        lastStratOptsSig = optsSig;
        const opts = ['<option value="">Выберите .bat-стратегию...</option>']
          .concat(strategies.map((p) => {
            const name = p.split(/[\\/]/).pop();
            const sel = p.toLowerCase() === curPath ? " selected" : "";
            return `<option value="${escapeHtml(p)}"${sel}>${escapeHtml(name)}</option>`;
          }));
        stratSel.innerHTML = opts.join("");
      }
      $("btnAutotestZapret").style.display = strategies.length > 0 ? "inline-flex" : "none";
    } else {
      stratRow.style.display = "none";
    }

    const listFiles = Array.isArray(st.zapret_list_files) ? st.zapret_list_files : [];
    const listDetails = $("zapretListFilesDetails");
    const listCount = $("zapretListFilesCount");
    const listRow = $("zapretListFilesRow");
    const listSig = listFiles.join("|");
    if (listFiles.length > 0) {
      listDetails.style.display = "block";
      listCount.textContent = `(${listFiles.length})`;
      if (listSig !== lastListFilesSig) {
        lastListFilesSig = listSig;
        listRow.innerHTML = listFiles.map((fp) => {
          const nm = fp.split(/[\\/]/).pop();
          return `<button class="list-file-chip" data-open-list="${escapeHtml(fp)}" title="Открыть в Блокноте: ${escapeHtml(fp)}">📄 ${escapeHtml(nm)}</button>`;
        }).join("");
        listRow.querySelectorAll("[data-open-list]").forEach((btn) => {
          btn.addEventListener("click", () => invoke("open_list_file", { path: btn.dataset.openList }));
        });
      }
    } else {
      listDetails.style.display = "none";
      listDetails.open = false;
    }

    if ($("optTgwsWatchdog")) {
      $("optTgwsWatchdog").checked = Boolean(toolsCfg.tgws_watchdog);
    }

    // TG WS Proxy
    const t = st.tgws;
    $("cardTgws").classList.toggle("online", Boolean(t.running));
    const tTag = $("tgwsStatusTag");
    tTag.textContent = t.running ? "Работает" : "Остановлен";
    tTag.className = `status-tag ${t.running ? "ok" : "idle"}`;
    $("tgwsExeSub").textContent = t.exe_name || "tgwsproxy.exe";
    $("tgwsPid").textContent = t.pid ?? "—";
    $("tgwsRam").textContent = t.running && t.ram_mb > 0 ? formatMb(t.ram_mb) : "—";
    $("tgwsPorts").textContent = t.listening_ports?.length ? t.listening_ports.join(", ") : "—";
    $("tgwsWl").textContent = t.whitelisted ? "Защищён" : "Не защищён";
    $("tgwsWl").style.color = t.whitelisted ? "var(--emerald)" : "var(--amber)";
    if (document.activeElement !== $("tgwsPathInput")) {
      $("tgwsPathInput").value = toolsCfg.tgws_path || t.exe_path || "";
    }
    const tgState = $("toolTelegramState");
    if (!st.telegram_running) {
      tgState.textContent = "Telegram: не запущен";
      tgState.style.color = "var(--text-dim)";
    } else if (st.telegram_via_proxy) {
      tgState.textContent = `Telegram: через прокси (:${st.telegram_proxy_port})`;
      tgState.style.color = "var(--emerald)";
    } else if (t.running && t.listening_ports?.length) {
      tgState.textContent = "Telegram: запущен (без прокси)";
      tgState.style.color = "var(--amber)";
    } else {
      tgState.textContent = "Telegram: запущен";
      tgState.style.color = "var(--text-dim)";
    }
    const loopEl = $("toolTgwsLoop");
    const copyBtn = $("btnCopyTgwsProxy");
    if (t.listening_ports?.length) {
      const addr = `127.0.0.1:${t.listening_ports[0]}`;
      loopEl.textContent = `Локальный прокси: ${addr}`;
      loopEl.style.color = "var(--cyan)";
      copyBtn.style.display = "inline-flex";
      copyBtn.dataset.addr = addr;
    } else {
      loopEl.textContent = "Локальный прокси: —";
      loopEl.style.color = "var(--text-faint)";
      copyBtn.style.display = "none";
      copyBtn.dataset.addr = "";
    }

    // Chain summary
    const chain = [
      { name: "Zapret", exe: z.exe_name || "winws.exe", info: z },
      { name: "TG WS Proxy", exe: t.exe_name || "tgwsproxy.exe", info: t },
      { name: "Atlas", exe: st.atlas.exe_name || "atlas-network.exe", info: st.atlas },
      { name: "DNS Widget", exe: st.dns_widget.exe_name || "dnstraywidget.exe", info: st.dns_widget },
    ];
    $("toolsChainGrid").innerHTML = chain.map((c) => {
      const tagClass = c.info.whitelisted ? "ok" : "warn";
      const tagText = c.info.whitelisted ? "В белом списке" : "Не защищён";
      const runText = c.info.running
        ? (c.info.ram_mb > 0 ? `запущен (${formatMb(c.info.ram_mb)})` : "запущен (права админа)")
        : "выкл";
      return `
        <div class="chain-item">
          <div class="chain-top">
            <span class="chain-name">${escapeHtml(c.name)}</span>
            <span class="status-tag ${tagClass}">${tagText}</span>
          </div>
          <div class="chain-meta">${escapeHtml(c.exe)} • ${runText}</div>
        </div>
      `;
    }).join("");
  }

  async function saveToolPath(key, path) {
    const cfg = structuredClone(snapshot.config);
    cfg.tools = cfg.tools || { zapret_path: "", tgws_path: "" };
    cfg.tools[key] = path.trim();
    await saveCfg(cfg);
  }

  async function resolveToolPath(tool) {
    const input = tool === "zapret" ? $("zapretPathInput") : $("tgwsPathInput");
    const cfgKey = tool === "zapret" ? "zapret_path" : "tgws_path";
    let path = input.value.trim();
    if (!path) {
      toast("Укажите путь к файлу (.bat или .exe)");
      const picked = await invoke("pick_tool_file", {
        title: tool === "zapret" ? "Выберите .bat-стратегию Zapret" : "Выберите TG WS Proxy (.exe / .bat)",
      });
      if (!picked) return "";
      path = picked;
      input.value = path;
      await saveToolPath(cfgKey, path);
    } else {
      await saveToolPath(cfgKey, path);
    }
    return path;
  }

  async function startTool(tool) {
    if (toolActionBusy) return;
    toolActionBusy = true;
    setToolButtonsDisabled(true);
    try {
      const path = await resolveToolPath(tool);
      if (!path) return;
      const res = await invoke("launch_tool", { tool, path });
      toast(res?.ok ? `${tool === "zapret" ? "Zapret" : "TG WS Proxy"}: ${res.message}` : `Ошибка: ${res?.message}`);
      setTimeout(() => loadToolsStatus(true), 1100);
    } finally {
      setTimeout(() => {
        toolActionBusy = false;
        setToolButtonsDisabled(false);
      }, 600);
    }
  }

  async function stopTool(tool) {
    if (toolActionBusy) return;
    toolActionBusy = true;
    setToolButtonsDisabled(true);
    try {
      const res = await invoke("stop_tool", { tool });
      toast(res?.ok ? `${tool === "zapret" ? "Zapret" : "TG WS Proxy"}: ${res.message}` : `Ошибка: ${res?.message}`);
      await loadToolsStatus(true);
    } finally {
      toolActionBusy = false;
      setToolButtonsDisabled(false);
    }
  }

  async function restartTool(tool) {
    if (toolActionBusy) return;
    toolActionBusy = true;
    setToolButtonsDisabled(true);
    try {
      const path = await resolveToolPath(tool);
      if (!path) return;
      toast(`Перезапускаю ${tool === "zapret" ? "Zapret" : "TG WS Proxy"} с ожиданием остановки...`);
      const res = await invoke("restart_tool", { tool, path });
      toast(res?.ok ? `${tool === "zapret" ? "Zapret" : "TG WS Proxy"}: ${res.message}` : `Ошибка: ${res?.message}`);
      setTimeout(() => loadToolsStatus(true), 1100);
    } finally {
      toolActionBusy = false;
      setToolButtonsDisabled(false);
    }
  }

  // ─── Event Wiring ─────────────────────────────────────────────────────────
  function bindEvents() {
    // Window controls
    $("btnMin").addEventListener("click", () => currentWin?.minimize());
    $("btnMax").addEventListener("click", () => currentWin?.toggleMaximize());
    $("btnClose").addEventListener("click", () => invoke("hide_to_tray"));
    $("btnHideTray").addEventListener("click", () => invoke("hide_to_tray"));

    // Navigation
    document.querySelectorAll(".nav-item").forEach((btn) => {
      btn.addEventListener("click", () => switchTab(btn.dataset.tab));
    });
    document.querySelectorAll("[data-goto]").forEach((btn) => {
      btn.addEventListener("click", () => switchTab(btn.dataset.goto));
    });

    // Hero buttons
    $("btnToggleMode").addEventListener("click", () => invoke("toggle_game_mode"));
    $("btnQuickTrim").addEventListener("click", async () => {
      toast("Сжимаю память фоновых процессов...");
      const res = await invoke("trim_background_ram");
      toast(`Освобождено ${res.freed_mb} МБ (процессов: ${res.count})`);
      loadSnapshot();
    });
    $("btnQuickTemp").addEventListener("click", async () => {
      toast("Очищаю %TEMP%...");
      const res = await invoke("clean_temp");
      toast(`%TEMP% очищен: ${res.freed_mb} МБ (${res.count} файлов)`);
      loadSnapshot();
      loadCaches();
    });
    $("btnQuickStandby").addEventListener("click", async () => {
      toast("Очищаю Standby List...");
      const res = await invoke("purge_standby_list");
      toast(res?.ok ? `Standby List: ${res.message}` : `Standby List: ${res?.message || "требуются права администратора"}`);
      loadSnapshot();
    });

    // Games actions
    $("btnAddGameRunning").addEventListener("click", () => {
      loadProcesses();
      $("pickerSearch").value = "";
      $("pickerModal").classList.add("open");
      $("pickerSearch").focus();
    });
    $("btnCloseModal").addEventListener("click", () => $("pickerModal").classList.remove("open"));
    $("pickerModal").addEventListener("click", (e) => {
      if (e.target === $("pickerModal")) $("pickerModal").classList.remove("open");
    });
    $("pickerSearch").addEventListener("input", renderPickerList);

    $("btnAddGameFile").addEventListener("click", async () => {
      const path = await invoke("pick_exe_file");
      if (!path) return;
      const base = path.split(/[\\/]/).pop();
      addGame(base, base.replace(/\.exe$/i, ""), path);
    });

    // Processes toolbar
    $("btnRefreshProcs").addEventListener("click", loadProcesses);
    $("procSearch").addEventListener("input", renderProcesses);
    $("procFilters").querySelectorAll(".filter-pill").forEach((pill) => {
      pill.addEventListener("click", () => {
        procFilter = pill.dataset.filter;
        $("procFilters").querySelectorAll(".filter-pill").forEach((p) => p.classList.toggle("active", p === pill));
        renderProcesses();
      });
    });

    // Warning modal
    const closeWarnWithCancel = () => {
      const cfn = cancelWarnAction;
      closeWarningModal();
      if (cfn) cfn();
    };
    $("btnCloseWarn").addEventListener("click", closeWarnWithCancel);
    $("btnWarnCancel").addEventListener("click", closeWarnWithCancel);
    $("warningModal").addEventListener("click", (e) => {
      if (e.target === $("warningModal")) closeWarnWithCancel();
    });
    $("btnWarnConfirm").addEventListener("click", () => {
      const fn = pendingWarnAction;
      closeWarningModal();
      if (fn) fn();
    });

    // Network tab
    $("btnProbeNow").addEventListener("click", async () => {
      const ran = await probeNetwork();
      if (ran) toast("Пинг обновлён");
    });
    $("btnFlushDns").addEventListener("click", async () => {
      toast("Сбрасываю DNS-кэш...");
      const res = await invoke("flush_dns");
      toast(res?.ok ? "DNS-кэш успешно очищен" : `Ошибка: ${res?.message || "не удалось"}`);
      loadSnapshot();
    });
    $("btnAddNetTarget").addEventListener("click", () => {
      const label = $("netAddLabel").value.trim();
      const host = $("netAddHost").value.trim();
      const rawPort = $("netAddPort").value.trim();
      const port = rawPort === "" ? 443 : Number(rawPort);
      if (!host) {
        toast("Укажите IP или домен");
        return;
      }
      if (!Number.isInteger(port) || port < 1 || port > 65535) {
        toast("Порт должен быть от 1 до 65535");
        return;
      }
      const cfg = structuredClone(snapshot.config);
      cfg.network_targets = cfg.network_targets || [];
      if (cfg.network_targets.some((t) => t.host.toLowerCase() === host.toLowerCase() && Number(t.port) === port)) {
        toast(`Сервер ${host}:${port} уже добавлен`);
        return;
      }
      const id = `custom_${Date.now()}`;
      cfg.network_targets.push({ id, label: label || host, host, port, kind: "custom" });
      $("netAddLabel").value = "";
      $("netAddHost").value = "";
      $("netAddPort").value = "443";
      saveCfg(cfg, `Добавлен сервер: ${label || host}`).then(() => probeNetwork());
    });

    // Zapret & TG WS Proxy tab
    $("btnRefreshTools").addEventListener("click", () => {
      loadToolsStatus(true);
      toast("Проверяю HTTPS и статус утилит...");
    });
    $("btnRepairTools").addEventListener("click", async () => {
      if (toolActionBusy) return;
      toolActionBusy = true;
      setToolButtonsDisabled(true);
      try {
        toast("Сбрасываю DNS, перезапускаю Zapret и проверяю HTTPS...");
        const zapretPath = $("zapretPathInput").value.trim();
        const res = await invoke("repair_tools_network", { zapretPath });
        toast(res?.message || "Проверка завершена");
        await loadToolsStatus(true);
      } finally {
        toolActionBusy = false;
        setToolButtonsDisabled(false);
      }
    });
    $("zapretStrategySelect").addEventListener("change", async () => {
      const p = $("zapretStrategySelect").value;
      if (!p) return;
      $("zapretPathInput").value = p;
      await saveToolPath("zapret_path", p);
      toast(`Выбрана стратегия: ${p.split(/[\\/]/).pop()}`);
      loadToolsStatus(false);
    });
    $("btnOpenZapretLists").addEventListener("click", () => {
      const dir = $("btnOpenZapretLists").dataset.listsDir;
      if (!dir) return toast("Папка lists не найдена");
      invoke("open_tool_folder", { path: dir });
    });
    $("btnCopyTgwsProxy").addEventListener("click", async () => {
      const addr = $("btnCopyTgwsProxy").dataset.addr;
      if (!addr) return;
      try {
        await navigator.clipboard.writeText(addr);
        toast(`Скопировано: ${addr}`);
      } catch {
        toast(addr);
      }
    });
    $("optTgwsWatchdog").addEventListener("change", async () => {
      const cfg = structuredClone(snapshot.config);
      cfg.tools = cfg.tools || { zapret_path: "", tgws_path: "", tgws_watchdog: false };
      cfg.tools.tgws_watchdog = $("optTgwsWatchdog").checked;
      await saveCfg(
        cfg,
        cfg.tools.tgws_watchdog
          ? "Watchdog TG WS Proxy включён (автоперезапуск при падении)"
          : "Watchdog TG WS Proxy выключен"
      );
    });
    $("btnAutotestZapret").addEventListener("click", async () => {
      const btn = $("btnAutotestZapret");
      if (autotestBusy) {
        await invoke("stop_autotest");
        toast("Останавливаю автоподбор после текущей стратегии...");
        return;
      }
      const zapretPath = $("zapretPathInput").value.trim();
      if (!zapretPath) {
        toast("Сначала укажите папку или файл Zapret");
        return;
      }
      autotestBusy = true;
      toolActionBusy = true;
      setToolButtonsDisabled(true);
      btn.textContent = "Стоп";
      const box = $("zapretAutotestBox");
      box.style.display = "block";
      box.innerHTML = `<div class="empty-hint">Тестирую .bat-стратегии по HTTPS (YouTube + Discord)... это займёт 15–45 сек.</div>`;
      try {
        const res = await invoke("autotest_zapret", { zapretPath });
        toast(res?.message || "Автоподбор завершён");
        if (res?.results?.length) {
          box.innerHTML = res.results.map((r) => {
            const cls = r.selected ? "autotest-row best" : "autotest-row";
            const yt = r.yt_ok ? `YT ${r.yt_ms ?? "OK"} мс` : "YT ✕";
            const dc = r.dc_ok ? `DC ${r.dc_ms ?? "OK"} мс` : "DC ✕";
            return `
              <div class="${cls}">
                <span class="at-name">${r.selected ? "★ " : ""}${escapeHtml(r.name)}</span>
                <span class="at-metrics">
                  <b style="color:${r.yt_ok ? "var(--emerald)" : "var(--rose)"}">${yt}</b>
                  <b style="color:${r.dc_ok ? "var(--emerald)" : "var(--rose)"}">${dc}</b>
                </span>
              </div>
            `;
          }).join("");
        } else {
          box.innerHTML = `<div class="empty-hint">${escapeHtml(res?.message || "Нет результатов")}</div>`;
        }
        if (res?.chosen_path) {
          $("zapretPathInput").value = res.chosen_path;
          await loadSnapshot();
        }
        await loadToolsStatus(true);
      } finally {
        autotestBusy = false;
        toolActionBusy = false;
        setToolButtonsDisabled(false);
        btn.textContent = "Автоподбор";
      }
    });
    $("btnProtectAllTools").addEventListener("click", () => {
      const cfg = structuredClone(snapshot.config);
      const wl = new Set((cfg.background_rules.whitelist || []).map((x) => x.toLowerCase()));
      const exes = new Set([
        "winws.exe",
        "winws2.exe",
        "tgwsproxy.exe",
        "tgwsproxy_windows.exe",
        "atlas.exe",
        "atlas-network.exe",
        "dnstraywidget.exe",
      ]);
      if (lastToolsStatus) {
        for (const item of [
          lastToolsStatus.zapret,
          lastToolsStatus.tgws,
          lastToolsStatus.atlas,
          lastToolsStatus.dns_widget,
        ]) {
          const nm = (item?.exe_name || "").trim().toLowerCase();
          if (nm.endsWith(".exe")) exes.add(nm);
        }
      }
      for (const e of exes) {
        wl.add(e);
        cfg.background_rules.eco = (cfg.background_rules.eco || []).filter((x) => x.toLowerCase() !== e);
        cfg.background_rules.suspend = (cfg.background_rules.suspend || []).filter((x) => x.toLowerCase() !== e);
      }
      cfg.background_rules.whitelist = [...wl];
      saveCfg(cfg, "Все сетевые утилиты добавлены в белый список").then(() => loadToolsStatus(false));
    });
    $("btnPickZapret").addEventListener("click", async () => {
      const p = await invoke("pick_tool_file", { title: "Выберите .bat-стратегию Zapret" });
      if (!p) return;
      $("zapretPathInput").value = p;
      await saveToolPath("zapret_path", p);
      toast("Путь Zapret сохранён");
      loadToolsStatus(false);
    });
    $("btnPickTgws").addEventListener("click", async () => {
      const p = await invoke("pick_tool_file", { title: "Выберите файл TG WS Proxy (.exe / .bat)" });
      if (!p) return;
      $("tgwsPathInput").value = p;
      await saveToolPath("tgws_path", p);
      toast("Путь TG WS Proxy сохранён");
    });
    $("zapretPathInput").addEventListener("change", () => saveToolPath("zapret_path", $("zapretPathInput").value));
    $("tgwsPathInput").addEventListener("change", () => saveToolPath("tgws_path", $("tgwsPathInput").value));
    $("btnOpenZapretDir").addEventListener("click", () => {
      const p = $("zapretPathInput").value.trim();
      if (!p) return toast("Сначала укажите путь к Zapret");
      invoke("open_tool_folder", { path: p });
    });
    $("btnOpenTgwsDir").addEventListener("click", () => {
      const p = $("tgwsPathInput").value.trim();
      if (!p) return toast("Сначала укажите путь к TG WS Proxy");
      invoke("open_tool_folder", { path: p });
    });
    $("btnStartZapret").addEventListener("click", () => startTool("zapret"));
    $("btnStopZapret").addEventListener("click", () => stopTool("zapret"));
    $("btnRestartZapret").addEventListener("click", () => restartTool("zapret"));
    $("btnStartTgws").addEventListener("click", () => startTool("tgws"));
    $("btnStopTgws").addEventListener("click", () => stopTool("tgws"));
    $("btnRestartTgws").addEventListener("click", () => restartTool("tgws"));

    // Caches
    $("btnRescanCaches").addEventListener("click", () => {
      toast("Пересчитываю размеры кэшей...");
      loadCaches();
    });
    $("btnCleanCaches").addEventListener("click", async () => {
      const keys = [...selectedCaches];
      if (!keys.length) {
        toast("Отметьте хотя бы одну категорию");
        return;
      }
      const runClean = async () => {
        toast("Очищаю выбранные кэши...");
        const res = await invoke("clean_selected_caches", { keys });
        toast(`Освобождено ${res.freed_mb} МБ (${res.count} объектов)`);
        loadCaches();
        loadSnapshot();
      };
      if (keys.includes("recycle_bin")) {
        openWarningModal(
          "Очистить Корзину безвозвратно?",
          "Вы выбрали <strong>Корзину Windows</strong>. Файлы из неё будут удалены окончательно без возможности восстановления.",
          runClean
        );
        return;
      }
      await runClean();
    });

    // Settings
    const saveToggles = () => {
      const cfg = structuredClone(snapshot.config);
      cfg.auto_detect = $("optAutoDetect").checked;
      cfg.trim_background_ram_on_enter = $("optTrimRam").checked;
      cfg.clean_temp_on_enter = $("optCleanTemp").checked;
      cfg.show_notifications = $("optNotify").checked;
      cfg.auto_hide_on_game = $("optAutoHideOnGame").checked;
      cfg.purge_standby_on_game = $("optPurgeStandby").checked;
      cfg.pause_wsearch_on_game = $("optPauseWsearch").checked;
      cfg.suspend_amdrsserv_on_game = $("optSuspendAmd").checked;
      cfg.suspend_searchhost_on_game = $("optSuspendSearch").checked;
      cfg.suspend_winstore_on_game = $("optSuspendStore").checked;
      cfg.pause_gamingservices_on_game = $("optPauseGamingSvcs").checked;
      cfg.power_plan_on_game = $("optPowerPlan").value || "";
      saveCfg(cfg);
    };
    const RISKY_TOGGLE_WARNINGS = {
      optSuspendAmd: {
        title: "Заморозка AMDRSServ (оверлей AMD)",
        body: "Процесс <strong>amdrsserv.exe</strong> обслуживает оверлей и глобальные хоткеи AMD Radeon. Заморозка может вызвать залипание оверлея или проблемы при возврате из игры.",
      },
      optPauseWsearch: {
        title: "Остановка службы Windows Search",
        body: "Временная остановка <strong>WSearch</strong> принудительно завершает индексаторы Windows. На некоторых системах это может замедлять меню «Пуск» или давать фризы при переключении режима.",
      },
      optPauseGamingSvcs: {
        title: "Остановка Gaming Services",
        body: "Остановка <strong>GamingServices</strong> безопасна только для Steam/Epic и может сломать запуск игр Microsoft Store / Game Pass / Xbox.",
      },
    };
    ["optAutoDetect", "optTrimRam", "optCleanTemp", "optNotify", "optAutoHideOnGame", "optPurgeStandby", "optPauseWsearch", "optSuspendAmd", "optSuspendSearch", "optSuspendStore", "optPauseGamingSvcs", "optPowerPlan"].forEach((id) => {
      $(id).addEventListener("change", (ev) => {
        const warn = RISKY_TOGGLE_WARNINGS[id];
        if (warn && ev.target.checked) {
          openWarningModal(warn.title, warn.body, saveToggles, () => {
            ev.target.checked = false;
          });
          return;
        }
        saveToggles();
      });
    });
    $("btnSafeModeReset").addEventListener("click", () => {
      const cfg = structuredClone(snapshot.config);
      cfg.power_plan_on_game = "";
      cfg.pause_wsearch_on_game = false;
      cfg.pause_gamingservices_on_game = false;
      cfg.suspend_amdrsserv_on_game = false;
      cfg.suspend_searchhost_on_game = false;
      cfg.suspend_winstore_on_game = false;
      cfg.games = (cfg.games || []).map((g) => ({
        ...g,
        priority_mode: g.priority_mode === "high" ? "above_normal" : g.priority_mode,
      }));
      saveCfg(cfg, "Сброшено в безопасный режим (без заморозки служб/AMD и смены питания)");
    });
    $("optAutostart").addEventListener("change", async () => {
      const ok = await invoke("set_autostart", { enabled: $("optAutostart").checked });
      $("optAutostart").checked = ok;
      if (snapshot) snapshot.autostart_enabled = ok;
      toast(ok ? "Автозапуск с правами администратора включён (Планировщик заданий)" : "Автозапуск выключен (или запрос прав отменён)");
    });
    $("btnSaveHotkey").addEventListener("click", async () => {
      const hk = $("optHotkey").value.trim();
      if (!hk) return;
      const cfg = structuredClone(snapshot.config);
      cfg.hotkey = hk;
      await saveCfg(cfg);
      if (snapshot?.hotkey_error) {
        toast(snapshot.hotkey_error);
      } else {
        toast(`Хоткей обновлён: ${hk}`);
      }
    });
    $("btnQuitApp").addEventListener("click", () => invoke("quit_app"));

    // Listen to backend state events
    if (isTauri && tauri.event && tauri.event.listen) {
      tauri.event.listen("state-changed", (ev) => {
        if (ev.payload) {
          snapshot = ev.payload;
          renderSnapshot();
          renderProcesses();
        }
      });
    }
  }

  // ─── Mock fallback (browser preview without Tauri) ────────────────────────
  const mockState = {
    active: false,
    manual_mode: false,
    active_game_name: "",
    active_game_exe: "",
    last_freed_mb: 642.5,
    last_temp_freed_mb: 0,
    autostart_enabled: true,
    is_admin: false,
    ram: { total_gb: 32, used_gb: 11.4, available_gb: 20.6, percent: 36 },
    running_games: { "dota2.exe": { pid: 1234, priority_code: 0x8000, priority_name: "Выше среднего" } },
    config: {
      auto_detect: true,
      poll_interval_sec: 3,
      hotkey: "Ctrl+Alt+G",
      trim_background_ram_on_enter: true,
      clean_temp_on_enter: false,
      power_plan_on_game: "high",
      show_notifications: true,
      auto_hide_on_game: true,
      purge_standby_on_game: false,
      pause_wsearch_on_game: false,
      suspend_amdrsserv_on_game: false,
      suspend_searchhost_on_game: false,
      suspend_winstore_on_game: false,
      pause_gamingservices_on_game: false,
      ping_target: ["1.1.1.1", 443],
      network_targets: [
        { id: "cloudflare", label: "Cloudflare", host: "1.1.1.1", port: 443, kind: "dns" },
        { id: "google", label: "Google DNS", host: "8.8.8.8", port: 443, kind: "dns" },
        { id: "steam", label: "Steam / Valve", host: "store.steampowered.com", port: 443, kind: "game" },
        { id: "steamcommunity", label: "Steam Community", host: "steamcommunity.com", port: 443, kind: "game" },
      ],
      games: [
        { exe: "dota2.exe", name: "Dota 2", priority_mode: "high" },
        { exe: "cs2.exe", name: "Counter-Strike 2", priority_mode: "none" },
        { exe: "cyberpunk2077.exe", name: "Cyberpunk 2077", priority_mode: "above_normal" },
        { exe: "gta5.exe", name: "GTA V", priority_mode: "above_normal" },
      ],
      background_rules: {
        eco: ["chrome.exe", "steamwebhelper.exe", "yandexmusic.exe"],
        suspend: ["qbittorrent.exe"],
        whitelist: ["discord.exe", "tgwsproxy.exe"],
      },
    },
    logs: [
      "[19:02:14] Мониторинг запущен (Rust engine)",
      "[19:03:01] Игровой режим ВКЛ (Dota 2): игра=1, Eco=8, пауза=1, сжато ОЗУ=642.5 МБ",
      "[19:04:12] Очистка %TEMP%: освобождено 418.2 МБ (312 файлов)",
    ],
  };

  async function mockInvoke(cmd, args) {
    switch (cmd) {
      case "get_snapshot": return structuredClone(mockState);
      case "toggle_game_mode":
        mockState.active = !mockState.active;
        mockState.active_game_name = mockState.active ? "Dota 2" : "";
        mockState.active_game_exe = mockState.active ? "dota2.exe" : "";
        renderSnapshot();
        return;
      case "get_telemetry":
        return {
          cpu: 18 + Math.round(Math.random() * 24),
          gpu: 12 + Math.round(Math.random() * 38),
          ram: mockState.ram,
          ram_hw: { speed_mhz: 3600, ddr_type: "DDR4", modules: 2, label: "DDR4 3600 МГц" },
          ping_host: "1.1.1.1",
          ping_ms: 28 + Math.round(Math.random() * 16),
          atlas: { running: false, connected: false, host: "", ping_ms: null },
        };
      case "get_grouped_processes":
        return [
          { exe: "chrome.exe", display_name: "chrome.exe", ram_mb: 1480.2 },
          { exe: "discord.exe", display_name: "discord.exe", ram_mb: 612.4 },
          { exe: "steamwebhelper.exe", display_name: "steamwebhelper.exe", ram_mb: 495.8 },
          { exe: "yandexmusic.exe", display_name: "yandexmusic.exe", ram_mb: 318.1 },
          { exe: "qbittorrent.exe", display_name: "qbittorrent.exe", ram_mb: 144.6 },
        ];
      case "get_cache_targets":
        return [
          { key: "temp", title: "Временные файлы (%TEMP%)", desc: "Системный и программный временный мусор", size_mb: 842.5 },
          { key: "steam_html", title: "Кэш браузера Steam (htmlcache)", desc: "Кэш картинок, магазина и оверлея Steam", size_mb: 412.0 },
          { key: "amd_shader", title: "Кэш шейдеров AMD (DxCache / DxcCache)", desc: "Старые скомпилированные шейдеры", size_mb: 1580.4 },
          { key: "dx_shader", title: "Кэш DirectX (D3DSCache)", desc: "Временный кэш шейдеров Direct3D", size_mb: 126.3 },
          { key: "recycle_bin", title: "Корзина Windows", desc: "Удалённые файлы в корзине (14 шт.)", size_mb: 294.7 },
        ];
      case "list_power_plans":
        return {
          plans: [
            { guid: "bal", name: "Сбалансированная", active: false },
            { guid: "high", name: "Высокая производительность", active: true },
          ],
          active_guid: "high",
        };
      case "save_config":
        mockState.config = args.cfg;
        return structuredClone(mockState);
      case "set_autostart":
        mockState.autostart_enabled = Boolean(args.enabled);
        return mockState.autostart_enabled;
      case "load_game_icons": return {};
      case "probe_network": {
        const items = (mockState.config.network_targets || []).map((t, i) => ({
          ...t,
          ping_ms: Math.random() < 0.04 ? null : 24 + i * 11 + Math.round(Math.random() * 14),
        }));
        return { items, atlas: { running: false, connected: false, host: "", ping_ms: null } };
      }
      case "flush_dns":
        return { ok: true, message: "Кэш сопоставителя DNS успешно очищен." };
      case "get_tools_status":
        return {
          zapret: { running: true, pid: 4120, exe_name: "winws.exe", exe_path: "C:\\zapret\\bin\\winws2.exe", ram_mb: 18.4, listening_ports: [], service_status: "RUNNING", whitelisted: true },
          tgws: { running: true, pid: 6328, exe_name: "TgWsProxy_windows.exe", exe_path: "C:\\TgWsProxy\\TgWsProxy_windows.exe", ram_mb: 44.2, listening_ports: [1080], service_status: "", whitelisted: true },
          telegram_running: true,
          telegram_via_proxy: true,
          telegram_proxy_port: 1080,
          atlas: { running: false, pid: null, exe_name: "", exe_path: "", ram_mb: 0, listening_ports: [], service_status: "", whitelisted: false },
          dns_widget: { running: true, pid: 2912, exe_name: "DNSTrayWidget.exe", exe_path: "", ram_mb: 24.1, listening_ports: [], service_status: "", whitelisted: true },
          windivert_status: "RUNNING",
          zapret_service_name: "zapret",
          zapret_strategies: ["C:\\zapret\\general.bat", "C:\\zapret\\general (ALT).bat"],
          zapret_is_raw_exe: false,
          zapret_lists_dir: "C:\\zapret\\lists",
          zapret_list_files: ["C:\\zapret\\lists\\list-general.txt", "C:\\zapret\\lists\\list-exclude.txt"],
          youtube_ping_ms: 142,
          discord_ping_ms: 186,
          youtube_check: { ok: true, status_code: 200, latency_ms: 142, detail: "HTTPS 200" },
          discord_check: { ok: true, status_code: 200, latency_ms: 186, detail: "HTTPS 200" },
        };
      case "launch_tool": return { ok: true, message: "Запущено (демо)" };
      case "stop_tool": return { ok: true, message: "Остановлено (демо)" };
      case "restart_tool": return { ok: true, message: "Перезапущено (демо)" };
      case "repair_tools_network": return { ok: true, message: "DNS сброшен • Zapret перезапущен • YouTube: OK • Discord: OK" };
      case "autotest_zapret": return {
        ok: true,
        message: "Выбрана лучшая стратегия: general.bat",
        chosen_path: "C:\\zapret\\general.bat",
        results: [
          { path: "C:\\zapret\\general.bat", name: "general.bat", yt_ok: true, yt_ms: 142, dc_ok: true, dc_ms: 186, selected: true },
          { path: "C:\\zapret\\general (ALT).bat", name: "general (ALT).bat", yt_ok: true, yt_ms: 210, dc_ok: false, dc_ms: null, selected: false },
        ],
      };
      case "stop_autotest": return null;
      case "open_list_file": return null;
      case "open_tool_folder": return null;
      case "pick_exe_file": return null;
      case "pick_tool_file": return null;
      case "purge_standby_list": return { ok: true, freed_mb: 512.0, message: "Освобождено ~512 МБ кэша ОЗУ (демо)" };
      case "hide_to_tray": return null;
      case "quit_app": return null;
      case "trim_background_ram": return { freed_mb: 421.3, count: 14 };
      case "clean_temp": return { freed_mb: 318.0, count: 204 };
      case "clean_selected_caches": return { freed_mb: 1380.8, count: 512 };
      default: return null;
    }
  }

  function initChartResizeObserver() {
    if (typeof ResizeObserver === "undefined") return;
    let rafId = 0;
    const ro = new ResizeObserver((entries) => {
      let changed = false;
      for (const entry of entries) {
        const el = entry.target;
        const w = Math.round(entry.contentRect.width);
        const h = Math.round(entry.contentRect.height);
        if (w > 10 && h > 10 && el.dataset.lastSize !== `${w}x${h}`) {
          changed = true;
          break;
        }
      }
      if (!changed || rafId) return;
      rafId = requestAnimationFrame(() => {
        rafId = 0;
        for (const [id, st] of lastSparkState.entries()) {
          drawSparkline(id, st.values, st.color, st.maxVal);
        }
        if (lastNetSeries) renderNetChart(lastNetSeries);
      });
    });
    for (const id of ["sparkCpu", "sparkGpu", "sparkPing", "netChartSvg"]) {
      const el = $(id);
      if (el) ro.observe(el);
    }
  }

  // ─── Boot ─────────────────────────────────────────────────────────────────
  bindEvents();
  initChartResizeObserver();
  loadSnapshot().then(() => {
    loadIcons();
    loadPowerPlans();
    loadCaches();
    pollTelemetry();
    setInterval(() => {
      pollTelemetry();
      loadSnapshot();
      if (currentTab === "network") probeNetwork();
      if (currentTab === "tools") loadToolsStatus();
    }, 2500);
  });
})();
