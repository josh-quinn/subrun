(() => {
  const KNOWN_BACKENDS = ["claude", "copilot", "agy", "codex-acp", "gemini", "vscode-lm"];
  const VIEW_TITLES = {
    traffic: "Live Traffic & Inspector",
    pool: "Subscription Pool & Quotas",
    tls: "TLS Handshake Diagnostics",
    config: "Configuration & Model Aliases",
    hybrid: "Hybrid Local Pre-Routing",
  };
  const PROTOCOL_LABELS = {
    openai_chat: "OpenAI Chat",
    openai_responses: "Responses",
    anthropic_messages: "Anthropic",
    gemini_generate: "Gemini",
  };

  // Bootstrap session token strictly from URL fragment (never query string).
  const hashRaw = window.location.hash.startsWith("#") ? window.location.hash.slice(1) : "";
  const hashParams = new URLSearchParams(hashRaw);
  const hashToken = (hashParams.get("token") || "").trim();
  if (hashParams.has("token")) {
    window.history.replaceState({}, "", window.location.pathname + window.location.search);
  }
  let token = hashToken || sessionStorage.getItem("subrun_ui_token") || "";

  let requests = [];
  let selectedRequestId = null;
  let lastState = null;
  let lastConfig = null;
  let cfgMode = "form";
  let pingResults = {};
  let eventAbortController = null;
  let eventReconnectTimer = null;

  const $ = (id) => document.getElementById(id);

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function formatCompact(n) {
    const val = Number(n || 0);
    if (val >= 1_000_000) return `${(val / 1_000_000).toFixed(2)}M`;
    if (val >= 10_000) return `${(val / 1_000).toFixed(1)}K`;
    return val.toLocaleString();
  }

  function protocolLabel(raw) {
    return PROTOCOL_LABELS[raw] || raw || "unknown";
  }

  function barClass(pct, shed) {
    if (shed || pct >= 90) return "err";
    if (pct >= 70) return "warn";
    return "ok";
  }

  function setStatus(id, text, isErr) {
    const el = $(id);
    if (!el) return;
    el.textContent = text;
    el.className = "status-line " + (text ? (isErr ? "err" : "ok") : "");
  }

  function showAuthBanner(show) {
    $("authBanner").classList.toggle("visible", show);
  }

  // Theme management (Dark default or OS preference, switchable in sidebar)
  function initTheme() {
    const saved = localStorage.getItem("subrun_ui_theme");
    const prefersLight = window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches;
    const initial = saved === "light" || saved === "dark" ? saved : (prefersLight ? "light" : "dark");
    applyTheme(initial, false);
  }

  function applyTheme(theme, persist) {
    document.documentElement.setAttribute("data-theme", theme);
    $("themeLabel").textContent = theme === "light" ? "Light" : "Dark";
    if (persist) {
      localStorage.setItem("subrun_ui_theme", theme);
    }
  }

  // Navigation & Mobile Drawer
  const tabButtons = Array.from(document.querySelectorAll('.nav-item[role="tab"]'));

  function setActiveView(view) {
    const targetView = VIEW_TITLES[view] ? view : "traffic";
    for (const btn of tabButtons) {
      const isSelected = btn.dataset.view === targetView;
      btn.classList.toggle("active", isSelected);
      btn.setAttribute("aria-selected", isSelected ? "true" : "false");
      btn.setAttribute("tabindex", isSelected ? "0" : "-1");
      const panel = $(`view-${btn.dataset.view}`);
      if (panel) {
        panel.hidden = !isSelected;
        panel.classList.toggle("active", isSelected);
      }
    }
    $("viewTitle").textContent = VIEW_TITLES[targetView];
    closeSidebar();
  }

  function openSidebar() {
    $("sidebar").classList.add("open");
    $("sidebarBackdrop").hidden = false;
    $("menuBtn").setAttribute("aria-expanded", "true");
  }

  function closeSidebar() {
    $("sidebar").classList.remove("open");
    $("sidebarBackdrop").hidden = true;
    $("menuBtn").setAttribute("aria-expanded", "false");
  }

  // Authenticated API client (Bearer header strictly)
  async function apiFetch(path, opts = {}) {
    const headers = Object.assign({ Authorization: `Bearer ${token}` }, opts.headers || {});
    const resp = await fetch(path, Object.assign({}, opts, { headers }));
    if (resp.status === 401) {
      showAuthBanner(true);
      throw new Error("Unauthorized — provide control-plane session token");
    }
    showAuthBanner(false);
    const data = await resp.json().catch(() => ({}));
    if (!resp.ok) {
      throw new Error(data.error || `HTTP ${resp.status}`);
    }
    return data;
  }

  function renderHealthStrip(pool, localPreRoute) {
    const strip = $("healthStrip");
    strip.innerHTML = "";
    const members = (pool && pool.members) || [];
    for (const m of members) {
      let dotClass = "ok";
      let stateText = "ready";
      if (m.drained) {
        dotClass = "err";
        stateText = "drained";
      } else if (m.cooldown_remaining_secs > 0) {
        dotClass = "warn";
        stateText = `${m.cooldown_remaining_secs}s`;
      } else if (m.shed) {
        dotClass = "warn";
        stateText = "shed";
      } else if (m.pinned) {
        dotClass = "accent";
        stateText = "pinned";
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "health-pill";
      btn.dataset.jumpView = "pool";
      btn.innerHTML = `<span class="dot ${dotClass}" aria-hidden="true"></span><span>${esc(m.backend)}</span><span class="muted-xs">${esc(stateText)}</span>`;
      strip.appendChild(btn);
    }
    if (localPreRoute) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "health-pill";
      btn.dataset.jumpView = "hybrid";
      const dotClass = localPreRoute.enabled ? "ok" : "";
      const stateText = localPreRoute.enabled ? localPreRoute.model : "off";
      btn.innerHTML = `<span class="dot ${dotClass}" aria-hidden="true"></span><span>local-preroute</span><span class="muted-xs">${esc(stateText)}</span>`;
      strip.appendChild(btn);
    }
  }

  function renderPool(pool) {
    $("kpiSticky").textContent = String(pool.sticky_sessions || 0);
    $("poolModePill").textContent = pool.is_pool ? `${(pool.members || []).length} backends · pool` : "single backend";
    $("navPoolCount").textContent = String((pool.members || []).length);
    const list = $("poolList");
    list.innerHTML = "";
    for (const m of pool.members || []) {
      const ping = pingResults[m.backend];
      const tags = [];
      if (m.primary) tags.push(`<span class="tag accent">primary</span>`);
      if (m.pinned) tags.push(`<span class="tag ok">pinned</span>`);
      if (m.drained) tags.push(`<span class="tag err">drained</span>`);
      if (m.shed) tags.push(`<span class="tag warn">quota-shed</span>`);
      if (m.cooldown_remaining_secs > 0) {
        tags.push(`<span class="tag warn">cooldown ${m.cooldown_remaining_secs}s</span>`);
      }
      if (ping) {
        tags.push(`<span class="tag ${ping.ok ? "ok" : "err"}">${ping.ok ? "ok" : "fail"} ${ping.latency_ms}ms</span>`);
      }
      const w5 = m.window_5h;
      const w7 = m.window_7d;
      const div = document.createElement("div");
      div.className = "member";
      div.innerHTML = `
        <div class="member-top">
          <div class="member-name">${esc(m.backend)} ${tags.join(" ")}</div>
          <div class="actions">
            ${pool.is_pool ? `
              <button class="compact" type="button" data-act="pin" data-b="${esc(m.backend)}">${m.pinned ? "Unpin" : "Pin"}</button>
              <button class="compact ${m.drained ? "" : "danger"}" type="button" data-act="drain" data-b="${esc(m.backend)}" data-v="${!m.drained}">${m.drained ? "Undrain" : "Drain"}</button>
              ${m.cooldown_remaining_secs > 0 ? `<button class="compact" type="button" data-act="clear" data-b="${esc(m.backend)}">Clear Cooldown</button>` : ""}
            ` : ""}
            <button class="compact" type="button" data-act="ping" data-b="${esc(m.backend)}">Ping</button>
          </div>
        </div>
        <div class="bars">
          <div class="bar-row">
            <span>5h</span>
            <progress class="meter ${barClass(w5.utilization_pct, w5.shed)}" value="${w5.utilization_pct}" max="100" aria-label="${esc(m.backend)} 5-hour request quota utilization"></progress>
            <span>${w5.requests_used}/${w5.requests_limit || "∞"} req</span>
          </div>
          <div class="bar-row">
            <span>7d</span>
            <progress class="meter ${barClass(w7.utilization_pct, w7.shed)}" value="${w7.utilization_pct}" max="100" aria-label="${esc(m.backend)} 7-day token quota utilization"></progress>
            <span>${formatCompact(w7.tokens_used)}/${w7.tokens_limit ? formatCompact(w7.tokens_limit) : "∞"} tok</span>
          </div>
        </div>
        ${ping ? `<div class="muted mono">${esc(ping.detail)}</div>` : ""}
      `;
      list.appendChild(div);
    }
  }

  function renderHybridOverview(cfg) {
    const badge = $("hybridStatusBadge");
    const navBadge = $("navHybridState");
    const grid = $("hybridOverview");
    grid.innerHTML = "";
    if (!cfg) {
      badge.className = "tag";
      badge.textContent = "not configured";
      navBadge.className = "nav-badge mono";
      navBadge.textContent = "off";
      grid.innerHTML = `
        <div class="empty-state">
          <strong>Hybrid local pre-routing is not configured</strong>
          <span>Route short, simple turns to a loopback Ollama or LM Studio model before falling back to your paid subscription pool.</span>
        </div>
      `;
      return;
    }
    badge.className = cfg.enabled ? "tag ok" : "tag warn";
    badge.textContent = cfg.enabled ? "enabled" : "disabled";
    navBadge.className = `nav-badge mono ${cfg.enabled ? "ok" : ""}`;
    navBadge.textContent = cfg.enabled ? "on" : "off";

    const cells = [
      ["Loopback Endpoint", cfg.url],
      ["Local Model", cfg.model],
      ["Max Prompt Chars", String(cfg.max_prompt_chars)],
      ["Max Messages", String(cfg.max_messages)],
      ["Timeout", `${cfg.timeout_secs}s`],
      ["Tool Turns", cfg.allow_tools ? "Allowed locally" : "Bypass to subscription pool"],
      ["Structured JSON", cfg.allow_structured ? "Allowed locally" : "Bypass to subscription pool"],
      ["Auth Token", cfg.token_configured ? "Configured (masked)" : "None"],
    ];
    for (const [label, val] of cells) {
      const box = document.createElement("div");
      box.className = "insp-block";
      box.innerHTML = `<div class="insp-label">${esc(label)}</div><div class="insp-value mono">${esc(val)}</div>`;
      grid.appendChild(box);
    }
  }

  function renderTls(diag) {
    const total = diag.total_failures || 0;
    $("kpiTls").textContent = String(total);
    $("tlsSummary").textContent = `${total} total failure(s)`;
    const navBadge = $("navTlsCount");
    navBadge.textContent = String(total);
    navBadge.className = `nav-badge mono ${total > 0 ? "warn" : ""}`;

    const catStrip = $("tlsCategories");
    catStrip.innerHTML = "";
    const cats = diag.by_category || {};
    for (const [cat, count] of Object.entries(cats)) {
      const el = document.createElement("span");
      el.className = "tag warn";
      el.textContent = `${cat}: ${count}`;
      catStrip.appendChild(el);
    }

    const list = $("tlsList");
    list.innerHTML = "";
    const items = (diag.recent || []).slice().reverse();
    if (items.length === 0) {
      list.innerHTML = `
        <div class="empty-state">
          <strong>No TLS handshake failures recorded</strong>
          <span>Allowlisted AI host handshake errors (certificate pinning, unknown CA, or static webpki-roots clients) appear here live with remediation commands.</span>
        </div>
      `;
      return;
    }
    for (const ev of items) {
      const ts = ev.timestamp_unix_secs ? new Date(ev.timestamp_unix_secs * 1000).toLocaleTimeString() : "";
      const el = document.createElement("div");
      el.className = "tls-item";
      el.innerHTML = `
        <div class="row-between">
          <strong class="mono">${esc(ev.host)} · ${esc(ev.category)} ${ts ? `<span class="muted">(${esc(ts)})</span>` : ""}</strong>
          <button class="compact" type="button" data-copy="${esc(ev.remediation)}">Copy Fix</button>
        </div>
        <div class="muted mono">${esc(ev.alert_detail)}</div>
        <div>${esc(ev.remediation)}</div>
      `;
      list.appendChild(el);
    }
  }

  function filteredRequests() {
    const filter = $("filterInput").value.trim().toLowerCase();
    const proto = $("protocolFilter").value;
    const errorsOnly = $("errorsOnlyToggle").checked;
    return requests.slice().reverse().filter((r) => {
      if (proto && r.protocol !== proto) return false;
      if (errorsOnly && !(r.error_summary || (r.status_code && r.status_code >= 400))) return false;
      if (!filter) return true;
      const hay = `${r.id || ""} ${r.protocol} ${protocolLabel(r.protocol)} ${r.model} ${r.backend} ${(r.tool_names || []).join(" ")} ${r.error_summary || ""}`.toLowerCase();
      return hay.includes(filter);
    });
  }

  function renderInspector(selected) {
    const container = $("inspectorBody");
    const copyBtn = $("copyReqBtn");
    if (!selected) {
      copyBtn.disabled = true;
      container.innerHTML = `
        <div class="empty-state">
          <strong>No request selected</strong>
          <span>Select a row in the Request Stream to inspect protocol, routing decision, token split, and tool calls.</span>
        </div>
      `;
      return;
    }

    copyBtn.disabled = false;
    const ok = selected.status_code && selected.status_code < 400 && !selected.error_summary;
    const statusTag = selected.pending
      ? `<span class="tag accent">streaming</span>`
      : `<span class="tag ${ok ? "ok" : "err"}">${esc(selected.status_code || "done")}</span>`;

    const isLocal = String(selected.backend || "").toLowerCase().includes("local") ||
      String(selected.backend || "").toLowerCase().includes("ollama");
    const routingLabel = isLocal ? `Local Pre-Route (${selected.backend})` : `Subscription (${selected.backend})`;

    const inTok = Number(selected.input_tokens || 0);
    const outTok = Number(selected.output_tokens || 0);
    const totalTok = inTok + outTok;
    const inPct = totalTok > 0 ? Math.round((inTok / totalTok) * 100) : 0;

    const tools = selected.tool_names || [];
    const toolsHtml = tools.length
      ? tools.map((t) => `<span class="tag accent">${esc(t)}</span>`).join("")
      : `<span class="muted">None</span>`;

    const errBlock = selected.error_summary
      ? `<div class="insp-block"><div class="insp-label">Sanitized Error</div><div class="insp-value mono">${esc(selected.error_summary)}</div></div>`
      : "";

    container.innerHTML = `
      <div class="insp-block">
        <div class="row-between">
          <div>
            <div class="insp-label">Request ID</div>
            <div class="insp-value mono">${esc(selected.id || "—")}</div>
          </div>
          ${statusTag}
        </div>
      </div>

      <div class="insp-grid-2">
        <div class="insp-block">
          <div class="insp-label">Protocol</div>
          <div class="insp-value">${esc(protocolLabel(selected.protocol))}</div>
        </div>
        <div class="insp-block">
          <div class="insp-label">Routing Decision</div>
          <div class="insp-value mono">${esc(routingLabel)}</div>
        </div>
        <div class="insp-block">
          <div class="insp-label">Transport Mode</div>
          <div class="insp-value mono">${selected.stream ? "SSE Stream" : "JSON"}</div>
        </div>
        <div class="insp-block">
          <div class="insp-label">Latency</div>
          <div class="insp-value mono">${selected.pending ? "in flight" : `${selected.latency_ms} ms`}</div>
        </div>
      </div>

      <div class="insp-block">
        <div class="row-between">
          <span class="insp-label">Token Split</span>
          <span class="mono muted-xs">${formatCompact(inTok)} in / ${formatCompact(outTok)} out</span>
        </div>
        <progress class="meter" value="${inPct}" max="100" aria-label="Input versus output token ratio"></progress>
      </div>

      <div class="insp-block">
        <div class="row-between">
          <span class="insp-label">Stop Reason</span>
          <span class="tag">${esc(selected.stop_reason || (selected.pending ? "streaming" : "none"))}</span>
        </div>
        <div class="insp-label">Tool Calls (${tools.length})</div>
        <div class="tool-chips">${toolsHtml}</div>
      </div>
      ${errBlock}
    `;
  }

  function renderRequests() {
    const body = $("reqBody");
    const tableWrap = $("reqTableWrap");
    const emptyBox = $("reqEmptyState");
    const rows = filteredRequests();
    $("streamCountBadge").textContent = String(rows.length);
    $("navTrafficCount").textContent = String(requests.length);
    body.innerHTML = "";

    if (rows.length === 0) {
      selectedRequestId = null;
      const port = (lastState && lastState.listeners && lastState.listeners.http_port) || 8787;
      tableWrap.hidden = true;
      emptyBox.hidden = false;
      emptyBox.innerHTML = `
        <strong>No requests captured yet</strong>
        <span>Run any tool through <code>subrun exec -- &lt;cmd&gt;</code> or send traffic to <code>http://127.0.0.1:${esc(port)}/v1</code>.</span>
      `;
      renderInspector(null);
      return;
    }

    tableWrap.hidden = false;
    emptyBox.hidden = true;

    if (!selectedRequestId || !rows.some((r) => r.id === selectedRequestId)) {
      selectedRequestId = rows[0].id;
    }

    let selectedObj = null;
    for (const r of rows) {
      const isSelected = r.id === selectedRequestId;
      if (isSelected) selectedObj = r;
      const ts = new Date((r.timestamp_unix_secs || 0) * 1000).toLocaleTimeString();
      const ok = r.status_code && r.status_code < 400 && !r.error_summary;
      const statusCell = r.pending
        ? `<span class="tag accent">streaming</span>`
        : `<span class="tag ${ok ? "ok" : "err"}">${esc(r.status_code)}</span>`;

      const tr = document.createElement("tr");
      tr.className = `req-row${isSelected ? " selected" : ""}`;
      tr.tabIndex = 0;
      tr.dataset.reqId = r.id || "";
      tr.setAttribute("aria-selected", isSelected ? "true" : "false");
      tr.innerHTML = `
        <td>${esc(ts)}</td>
        <td><span class="tag">${esc(protocolLabel(r.protocol))}</span></td>
        <td class="td-model" title="${esc(r.model)}">${esc(r.model)}</td>
        <td>${esc(r.backend)}</td>
        <td>${statusCell}</td>
        <td>${r.pending ? "…" : `${r.latency_ms} ms`}</td>
        <td>${formatCompact(r.input_tokens)} / ${formatCompact(r.output_tokens)}</td>
      `;
      body.appendChild(tr);
    }

    renderInspector(selectedObj);
  }

  async function loadState() {
    try {
      const st = await apiFetch("/api/ui/state");
      lastState = st;
      $("versionPill").textContent = `v${st.version}`;
      const ports = [`HTTP :${st.listeners.http_port}`, `MITM :${st.listeners.mitm_port}`];
      if (st.listeners.transparent_addr) ports.push(`SNI ${st.listeners.transparent_addr}`);
      if (st.listeners.unix_bind) ports.push("Unix");
      $("portsPill").textContent = ports.join(" · ");

      $("kpiReqs").textContent = formatCompact(st.telemetry.total_requests || 0);
      $("kpiErrSub").textContent = `${st.telemetry.total_errors || 0} errors`;
      $("kpiActive").textContent = String(st.telemetry.active_requests || 0);
      $("kpiTokens").textContent = `${formatCompact(st.telemetry.total_input_tokens)} / ${formatCompact(st.telemetry.total_output_tokens)}`;

      const recent = (st.telemetry.recent || []).slice();
      const recentIds = new Set(recent.map((r) => r.id));
      const pending = requests.filter((r) => r.pending && !recentIds.has(r.id));
      requests = recent.concat(pending).slice(-200);

      renderHealthStrip(st.pool, st.local_preroute);
      renderPool(st.pool);
      renderHybridOverview(st.local_preroute);
      renderTls(st.tls_diagnostics);
      renderRequests();
      return true;
    } catch (err) {
      setStatus("poolMsg", err.message, true);
      return false;
    }
  }

  // Configuration Form <-> JSON bidirectional sync
  function buildEditableConfig(cfg) {
    return {
      pool: Array.isArray(cfg.pool) ? cfg.pool.slice() : [],
      sticky_ttl_secs: Number(cfg.sticky_ttl_secs || 0),
      default_cooldown_secs: Number(cfg.default_cooldown_secs || 60),
      quotas: cfg.quotas || {},
      aliases: cfg.aliases || {},
      vscode_lm: {
        url: (cfg.vscode_lm && cfg.vscode_lm.url) || null,
        clear_token: false,
      },
      local_preroute: cfg.local_preroute
        ? {
            enabled: Boolean(cfg.local_preroute.enabled),
            url: cfg.local_preroute.url || "",
            model: cfg.local_preroute.model || "",
            clear_token: false,
            max_prompt_chars: Number(cfg.local_preroute.max_prompt_chars || 600),
            max_messages: Number(cfg.local_preroute.max_messages || 4),
            allow_tools: Boolean(cfg.local_preroute.allow_tools),
            allow_structured: Boolean(cfg.local_preroute.allow_structured),
            timeout_secs: Number(cfg.local_preroute.timeout_secs || 10),
          }
        : null,
    };
  }

  function renderAliasRows(aliasesObj) {
    const list = $("cfgAliasesList");
    list.innerHTML = "";
    const entries = Object.entries(aliasesObj || {});
    if (entries.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "No model aliases configured. Click Add Alias to map a model name.";
      list.appendChild(empty);
      return;
    }
    for (const [aliasName, target] of entries) {
      appendAliasRow(aliasName, target.backend || "claude", target.model || "");
    }
  }

  function appendAliasRow(aliasName, backend, model) {
    const list = $("cfgAliasesList");
    if (list.firstElementChild && list.firstElementChild.classList.contains("muted")) {
      list.innerHTML = "";
    }
    const row = document.createElement("div");
    row.className = "alias-row";
    const options = KNOWN_BACKENDS.map(
      (b) => `<option value="${esc(b)}"${b === backend ? " selected" : ""}>${esc(b)}</option>`
    ).join("");
    row.innerHTML = `
      <input type="text" class="alias-key" value="${esc(aliasName)}" placeholder="alias (e.g. fast)" aria-label="Alias name" />
      <select class="alias-backend" aria-label="Target backend">${options}</select>
      <input type="text" class="alias-model" value="${esc(model)}" placeholder="target model (optional)" aria-label="Target model" />
      <button type="button" class="compact danger alias-remove">Remove</button>
    `;
    list.appendChild(row);
  }

  function populateFormFromEditable(editable, rawCfg) {
    const poolGrid = $("cfgPoolChecks");
    poolGrid.innerHTML = "";
    const activePool = new Set(editable.pool || []);
    for (const b of KNOWN_BACKENDS) {
      const label = document.createElement("label");
      label.className = "pool-check-item";
      label.innerHTML = `<input type="checkbox" value="${esc(b)}"${activePool.has(b) ? " checked" : ""} /><span>${esc(b)}</span>`;
      poolGrid.appendChild(label);
    }

    $("cfgStickyTtl").value = String(editable.sticky_ttl_secs ?? 300);
    $("cfgCooldown").value = String(editable.default_cooldown_secs ?? 60);

    $("cfgVscodeUrl").value = (editable.vscode_lm && editable.vscode_lm.url) || "";
    $("cfgVscodeToken").value = "";
    $("cfgVscodeClearToken").checked = Boolean(editable.vscode_lm && editable.vscode_lm.clear_token);
    const tokSet = rawCfg && rawCfg.vscode_lm && rawCfg.vscode_lm.token_configured;
    $("cfgVscodeTokenState").textContent = tokSet ? "(stored token configured)" : "(none stored)";

    const hp = editable.local_preroute;
    $("cfgHybridEnabled").checked = Boolean(hp && hp.enabled);
    $("cfgHybridAllowTools").checked = Boolean(hp && hp.allow_tools);
    $("cfgHybridAllowStructured").checked = Boolean(hp && hp.allow_structured);
    $("cfgHybridUrl").value = (hp && hp.url) || "";
    $("cfgHybridModel").value = (hp && hp.model) || "";
    $("cfgHybridMaxChars").value = String((hp && hp.max_prompt_chars) || 600);
    $("cfgHybridMaxMsgs").value = String((hp && hp.max_messages) || 4);
    $("cfgHybridTimeout").value = String((hp && hp.timeout_secs) || 10);

    renderAliasRows(editable.aliases || {});
  }

  function readPayloadFromForm() {
    let baseQuotas = {};
    try {
      const parsedJson = JSON.parse($("cfgEditor").value);
      if (parsedJson && typeof parsedJson.quotas === "object") {
        baseQuotas = parsedJson.quotas;
      }
    } catch (_) {
      baseQuotas = (lastConfig && lastConfig.quotas) || {};
    }

    const pool = Array.from(document.querySelectorAll('#cfgPoolChecks input[type="checkbox"]:checked'))
      .map((cb) => cb.value);

    const aliases = {};
    for (const row of document.querySelectorAll("#cfgAliasesList .alias-row")) {
      const key = row.querySelector(".alias-key").value.trim();
      const backend = row.querySelector(".alias-backend").value;
      const model = row.querySelector(".alias-model").value.trim();
      if (key) {
        aliases[key] = model ? { backend, model } : { backend };
      }
    }

    const vscodeUrl = $("cfgVscodeUrl").value.trim();
    const vscodeTok = $("cfgVscodeToken").value.trim();
    const vscodeLm = {
      url: vscodeUrl || null,
      clear_token: $("cfgVscodeClearToken").checked,
    };
    if (vscodeTok) vscodeLm.token = vscodeTok;

    const hpUrl = $("cfgHybridUrl").value.trim();
    const hpModel = $("cfgHybridModel").value.trim();
    const hpEnabled = $("cfgHybridEnabled").checked;
    const localPreRoute = hpEnabled || hpUrl || hpModel
      ? {
          enabled: hpEnabled,
          url: hpUrl,
          model: hpModel,
          clear_token: false,
          max_prompt_chars: Number($("cfgHybridMaxChars").value || 600),
          max_messages: Number($("cfgHybridMaxMsgs").value || 4),
          allow_tools: $("cfgHybridAllowTools").checked,
          allow_structured: $("cfgHybridAllowStructured").checked,
          timeout_secs: Number($("cfgHybridTimeout").value || 10),
        }
      : null;

    return {
      pool,
      sticky_ttl_secs: Number($("cfgStickyTtl").value || 0),
      default_cooldown_secs: Number($("cfgCooldown").value || 60),
      quotas: baseQuotas,
      aliases,
      vscode_lm: vscodeLm,
      local_preroute: localPreRoute,
    };
  }

  function switchConfigMode(mode) {
    if (mode === cfgMode) return;
    if (mode === "json") {
      const payload = readPayloadFromForm();
      $("cfgEditor").value = JSON.stringify(payload, null, 2);
      $("cfgFormPane").hidden = true;
      $("cfgJsonPane").hidden = false;
    } else {
      try {
        const parsed = JSON.parse($("cfgEditor").value);
        populateFormFromEditable(parsed, lastConfig);
      } catch (err) {
        setStatus("cfgMsg", `Fix JSON syntax before switching to Form: ${err.message}`, true);
        return;
      }
      $("cfgJsonPane").hidden = true;
      $("cfgFormPane").hidden = false;
    }
    cfgMode = mode;
    $("cfgModeFormBtn").classList.toggle("active", mode === "form");
    $("cfgModeFormBtn").setAttribute("aria-pressed", mode === "form" ? "true" : "false");
    $("cfgModeJsonBtn").classList.toggle("active", mode === "json");
    $("cfgModeJsonBtn").setAttribute("aria-pressed", mode === "json" ? "true" : "false");
  }

  async function loadConfig() {
    try {
      const cfg = await apiFetch("/api/ui/config");
      lastConfig = cfg;
      $("configPathLabel").textContent = `${cfg.config_path}${cfg.exists ? "" : " (not yet created)"}`;
      const editable = buildEditableConfig(cfg);
      $("cfgEditor").value = JSON.stringify(editable, null, 2);
      populateFormFromEditable(editable, cfg);
      const notes = [];
      if (cfg.vscode_lm && cfg.vscode_lm.token_configured) {
        notes.push("vscode_lm.token is configured (masked; preserved unless replaced or cleared).");
      }
      if (cfg.local_preroute && cfg.local_preroute.token_configured) {
        notes.push("local_preroute.token is configured (masked).");
      }
      setStatus("cfgMsg", notes.join(" "), false);
    } catch (err) {
      setStatus("cfgMsg", err.message, true);
    }
  }

  // Authenticated SSE streaming via fetch() + ReadableStream (Bearer header only)
  function handleSseMessage(rawData) {
    try {
      const msg = JSON.parse(rawData);
      if (msg.type === "request_started") {
        requests.push(Object.assign({ pending: true }, msg));
        if (requests.length > 200) requests.shift();
        if (lastState && lastState.telemetry) {
          lastState.telemetry.total_requests = (lastState.telemetry.total_requests || 0) + 1;
          lastState.telemetry.active_requests = (lastState.telemetry.active_requests || 0) + 1;
          $("kpiReqs").textContent = formatCompact(lastState.telemetry.total_requests);
          $("kpiActive").textContent = String(lastState.telemetry.active_requests);
        }
        renderRequests();
      } else if (msg.type === "request_completed") {
        const idx = requests.findIndex((r) => r.id === msg.id);
        if (idx >= 0) requests[idx] = msg;
        else requests.push(msg);
        if (requests.length > 200) requests.shift();
        loadState();
      } else if (msg.type === "pool_updated") {
        renderPool(msg);
        renderHealthStrip(msg, lastState ? lastState.local_preroute : null);
      } else if (msg.type === "tls_failure" || msg.type === "lagged") {
        loadState();
      }
    } catch (_) {}
  }

  function disconnectEvents() {
    if (eventReconnectTimer) {
      clearTimeout(eventReconnectTimer);
      eventReconnectTimer = null;
    }
    if (eventAbortController) {
      eventAbortController.abort();
      eventAbortController = null;
    }
  }

  async function connectEvents() {
    disconnectEvents();
    const controller = new AbortController();
    eventAbortController = controller;

    try {
      const resp = await fetch("/api/ui/events", {
        method: "GET",
        headers: {
          Authorization: `Bearer ${token}`,
          Accept: "text/event-stream",
        },
        signal: controller.signal,
      });

      if (resp.status === 401) {
        showAuthBanner(true);
        $("sseDot").className = "dot warn";
        $("sseText").textContent = "unauthorized";
        return;
      }
      if (!resp.ok || !resp.body) {
        throw new Error(`HTTP ${resp.status}`);
      }

      $("sseDot").className = "dot ok pulse";
      $("sseText").textContent = "live";

      const reader = resp.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";

      while (!controller.signal.aborted) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let boundary = buffer.indexOf("\n\n");
        while (boundary !== -1) {
          const frame = buffer.slice(0, boundary);
          buffer = buffer.slice(boundary + 2);
          const dataLines = frame
            .split("\n")
            .filter((line) => line.startsWith("data:"))
            .map((line) => line.slice(5).trimStart());
          if (dataLines.length > 0) {
            handleSseMessage(dataLines.join("\n"));
          }
          boundary = buffer.indexOf("\n\n");
        }
      }
    } catch (_) {
      if (controller.signal.aborted) {
        return;
      }
    }

    if (!controller.signal.aborted) {
      $("sseDot").className = "dot warn";
      $("sseText").textContent = "reconnecting";
      eventReconnectTimer = setTimeout(() => {
        connectEvents();
      }, 2000);
    }
  }

  async function pingAllBackends() {
    const members = (lastState && lastState.pool && lastState.pool.members) || [];
    if (members.length === 0) return;
    setStatus("poolMsg", `Pinging ${members.length} backend(s)...`, false);
    await Promise.all(
      members.map(async (m) => {
        try {
          const res = await apiFetch("/api/ui/ping", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ backend: m.backend }),
          });
          pingResults[m.backend] = res;
        } catch (err) {
          pingResults[m.backend] = { backend: m.backend, ok: false, latency_ms: 0, detail: err.message };
        }
      })
    );
    await loadState();
    const okCount = members.filter((m) => pingResults[m.backend] && pingResults[m.backend].ok).length;
    setStatus("poolMsg", `Ping complete: ${okCount}/${members.length} reachable.`, okCount === 0);
  }

  // Event Listeners
  for (const btn of tabButtons) {
    btn.addEventListener("click", () => setActiveView(btn.dataset.view));
    btn.addEventListener("keydown", (ev) => {
      const idx = tabButtons.indexOf(btn);
      let nextIdx = -1;
      if (ev.key === "ArrowDown" || ev.key === "ArrowRight") nextIdx = (idx + 1) % tabButtons.length;
      else if (ev.key === "ArrowUp" || ev.key === "ArrowLeft") nextIdx = (idx - 1 + tabButtons.length) % tabButtons.length;
      else if (ev.key === "Home") nextIdx = 0;
      else if (ev.key === "End") nextIdx = tabButtons.length - 1;
      if (nextIdx >= 0) {
        ev.preventDefault();
        tabButtons[nextIdx].focus();
        setActiveView(tabButtons[nextIdx].dataset.view);
      }
    });
  }

  $("menuBtn").addEventListener("click", () => {
    if ($("sidebar").classList.contains("open")) closeSidebar();
    else openSidebar();
  });
  $("sidebarBackdrop").addEventListener("click", closeSidebar);
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape" && $("sidebar").classList.contains("open")) {
      closeSidebar();
    }
  });

  $("themeToggleBtn").addEventListener("click", () => {
    const cur = document.documentElement.getAttribute("data-theme") || "dark";
    applyTheme(cur === "dark" ? "light" : "dark", true);
  });

  $("healthStrip").addEventListener("click", (ev) => {
    const btn = ev.target.closest("button[data-jump-view]");
    if (btn) setActiveView(btn.dataset.jumpView);
  });

  $("reqBody").addEventListener("click", (ev) => {
    const tr = ev.target.closest("tr.req-row");
    if (!tr) return;
    selectedRequestId = tr.dataset.reqId;
    renderRequests();
  });

  $("reqBody").addEventListener("keydown", (ev) => {
    if (ev.key !== "Enter" && ev.key !== " ") return;
    const tr = ev.target.closest("tr.req-row");
    if (!tr) return;
    ev.preventDefault();
    selectedRequestId = tr.dataset.reqId;
    renderRequests();
  });

  $("copyReqBtn").addEventListener("click", () => {
    const selected = requests.find((r) => r.id === selectedRequestId);
    if (!selected) return;
    navigator.clipboard?.writeText(JSON.stringify(selected, null, 2)).catch(() => {});
    $("copyReqBtn").textContent = "Copied";
    setTimeout(() => {
      $("copyReqBtn").textContent = "Copy Summary";
    }, 1200);
  });

  $("poolList").addEventListener("click", async (ev) => {
    const btn = ev.target.closest("button[data-act]");
    if (!btn) return;
    const act = btn.dataset.act;
    const backend = btn.dataset.b;
    try {
      if (act === "pin") {
        const unpin = btn.textContent === "Unpin";
        const res = await apiFetch("/api/ui/pool/pin", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend: unpin ? null : backend }),
        });
        renderPool(res.pool);
        renderHealthStrip(res.pool, lastState ? lastState.local_preroute : null);
        setStatus("poolMsg", unpin ? "Cleared backend pin." : `Pinned ${backend}.`, false);
      } else if (act === "drain") {
        const drained = btn.dataset.v === "true";
        const res = await apiFetch("/api/ui/pool/drain", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend, drained }),
        });
        renderPool(res.pool);
        renderHealthStrip(res.pool, lastState ? lastState.local_preroute : null);
        setStatus("poolMsg", `${drained ? "Drained" : "Undrained"} ${backend}.`, false);
      } else if (act === "clear") {
        const res = await apiFetch("/api/ui/pool/clear-cooldown", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend }),
        });
        renderPool(res.pool);
        renderHealthStrip(res.pool, lastState ? lastState.local_preroute : null);
        setStatus("poolMsg", `Cleared cooldown for ${backend}.`, false);
      } else if (act === "ping") {
        setStatus("poolMsg", `Pinging ${backend}...`, false);
        const res = await apiFetch("/api/ui/ping", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend }),
        });
        pingResults[backend] = res;
        await loadState();
        setStatus("poolMsg", `Ping ${backend}: ${res.ok ? "OK" : "FAIL"} (${res.latency_ms}ms) — ${res.detail}`, !res.ok);
      }
    } catch (err) {
      setStatus("poolMsg", err.message, true);
    }
  });

  $("tlsList").addEventListener("click", (ev) => {
    const btn = ev.target.closest("button[data-copy]");
    if (!btn) return;
    navigator.clipboard?.writeText(btn.dataset.copy || "").catch(() => {});
    btn.textContent = "Copied";
    setTimeout(() => {
      btn.textContent = "Copy Fix";
    }, 1200);
  });

  $("unpinBtn").addEventListener("click", async () => {
    try {
      const res = await apiFetch("/api/ui/pool/pin", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ backend: null }),
      });
      renderPool(res.pool);
      renderHealthStrip(res.pool, lastState ? lastState.local_preroute : null);
      setStatus("poolMsg", "Cleared backend pin.", false);
    } catch (err) {
      setStatus("poolMsg", err.message, true);
    }
  });

  $("pingAllBtn").addEventListener("click", pingAllBackends);
  $("poolPingAllBtn").addEventListener("click", pingAllBackends);
  $("refreshBtn").addEventListener("click", () => {
    loadState();
    loadConfig();
  });
  $("filterInput").addEventListener("input", renderRequests);
  $("protocolFilter").addEventListener("change", renderRequests);
  $("errorsOnlyToggle").addEventListener("change", renderRequests);
  $("clearFeedBtn").addEventListener("click", () => {
    requests = [];
    selectedRequestId = null;
    renderRequests();
  });

  $("cfgModeFormBtn").addEventListener("click", () => switchConfigMode("form"));
  $("cfgModeJsonBtn").addEventListener("click", () => switchConfigMode("json"));
  $("addAliasBtn").addEventListener("click", () => appendAliasRow("", "claude", ""));
  $("cfgAliasesList").addEventListener("click", (ev) => {
    const btn = ev.target.closest("button.alias-remove");
    if (btn) btn.closest(".alias-row").remove();
  });
  $("hybridEditBtn").addEventListener("click", () => {
    setActiveView("config");
    switchConfigMode("form");
    $("cfgHybridEnabled").focus();
  });

  $("cfgFormPane").addEventListener("submit", (ev) => {
    ev.preventDefault();
    $("saveCfgBtn").click();
  });

  $("reloadCfgBtn").addEventListener("click", loadConfig);
  $("saveCfgBtn").addEventListener("click", async () => {
    try {
      const payload = cfgMode === "form" ? readPayloadFromForm() : JSON.parse($("cfgEditor").value);
      const res = await apiFetch("/api/ui/config", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(payload),
      });
      if (res.config) {
        lastConfig = res.config;
        const editable = buildEditableConfig(res.config);
        $("cfgEditor").value = JSON.stringify(editable, null, 2);
        populateFormFromEditable(editable, res.config);
      }
      setStatus("cfgMsg", res.restart_note || "Saved config.json.", false);
    } catch (err) {
      setStatus("cfgMsg", err.message, true);
    }
  });

  // Server-verified session bootstrap (keeps CodeQL #10 resolved)
  async function startAuthenticatedSession() {
    const ok = await loadState();
    if (!ok) {
      disconnectEvents();
      return;
    }
    sessionStorage.setItem("subrun_ui_token", token);
    await loadConfig();
    connectEvents();
  }

  $("authBanner").addEventListener("submit", (ev) => {
    ev.preventDefault();
    token = $("tokenInput").value.trim();
    startAuthenticatedSession();
  });

  initTheme();
  startAuthenticatedSession();
})();
