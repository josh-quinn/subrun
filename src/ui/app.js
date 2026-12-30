(() => {
  const hashRaw = window.location.hash.startsWith("#") ? window.location.hash.slice(1) : "";
  const hashParams = new URLSearchParams(hashRaw);
  const hashToken = (hashParams.get("token") || "").trim();
  if (hashParams.has("token")) {
    window.history.replaceState({}, "", window.location.pathname + window.location.search);
  }
  let token = hashToken || sessionStorage.getItem("subrun_ui_token") || "";

  let requests = [];
  let pingResults = {};
  let eventAbortController = null;
  let eventReconnectTimer = null;

  const $ = (id) => document.getElementById(id);

  function showAuthBanner(show) {
    $("authBanner").classList.toggle("visible", show);
  }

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

  function setStatus(id, text, isErr) {
    const el = $(id);
    el.textContent = text;
    el.className = "status-line " + (text ? (isErr ? "err" : "ok") : "");
  }

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function barClass(pct, shed) {
    if (shed || pct >= 90) return "err";
    if (pct >= 70) return "warn";
    return "";
  }

  function renderPool(pool) {
    $("kpiSticky").textContent = String(pool.sticky_sessions || 0);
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
              <button data-act="pin" data-b="${esc(m.backend)}">${m.pinned ? "Unpin" : "Pin"}</button>
              <button data-act="drain" data-b="${esc(m.backend)}" data-v="${!m.drained}">${m.drained ? "Undrain" : "Drain"}</button>
              ${m.cooldown_remaining_secs > 0 ? `<button data-act="clear" data-b="${esc(m.backend)}">Clear Cooldown</button>` : ""}
            ` : ""}
            <button data-act="ping" data-b="${esc(m.backend)}">Ping</button>
          </div>
        </div>
        <div class="bars">
          <div class="bar-row">
            <span>5h</span>
            <progress class="meter ${barClass(w5.utilization_pct, w5.shed)}" value="${w5.utilization_pct}" max="100"></progress>
            <span>${w5.requests_used}/${w5.requests_limit || "∞"} req</span>
          </div>
          <div class="bar-row">
            <span>7d</span>
            <progress class="meter ${barClass(w7.utilization_pct, w7.shed)}" value="${w7.utilization_pct}" max="100"></progress>
            <span>${w7.tokens_used}/${w7.tokens_limit || "∞"} tok</span>
          </div>
        </div>
        ${ping ? `<div class="muted">${esc(ping.detail)}</div>` : ""}
      `;
      list.appendChild(div);
    }
  }

  function renderTls(diag) {
    $("kpiTls").textContent = String(diag.total_failures || 0);
    $("tlsSummary").textContent = `${diag.total_failures || 0} total failure(s)`;
    const list = $("tlsList");
    list.innerHTML = "";
    const items = (diag.recent || []).slice().reverse();
    if (items.length === 0) {
      list.innerHTML = `<div class="muted">No TLS handshake failures recorded.</div>`;
      return;
    }
    for (const ev of items) {
      const el = document.createElement("div");
      el.className = "tls-item";
      el.innerHTML = `
        <div class="row-between">
          <strong>${esc(ev.host)} · ${esc(ev.category)}</strong>
          <button data-copy="${esc(ev.remediation)}">Copy Fix</button>
        </div>
        <div class="muted">${esc(ev.alert_detail)}</div>
        <div>${esc(ev.remediation)}</div>
      `;
      list.appendChild(el);
    }
  }

  function renderRequests() {
    const filter = $("filterInput").value.trim().toLowerCase();
    const body = $("reqBody");
    body.innerHTML = "";
    const rows = requests.slice().reverse().filter((r) => {
      if (!filter) return true;
      const hay = `${r.protocol} ${r.model} ${r.backend} ${(r.tool_names || []).join(" ")} ${r.error_summary || ""}`.toLowerCase();
      return hay.includes(filter);
    });
    if (rows.length === 0) {
      body.innerHTML = `<tr><td colspan="8" class="muted">No requests yet.</td></tr>`;
      return;
    }
    for (const r of rows) {
      const ts = new Date((r.timestamp_unix_secs || 0) * 1000).toLocaleTimeString();
      const ok = r.status_code && r.status_code < 400 && !r.error_summary;
      const statusCell = r.pending
        ? `<span class="tag accent">streaming</span>`
        : `<span class="tag ${ok ? "ok" : "err"}">${esc(r.status_code)}</span>`;
      const tools = (r.tool_names || []).length ? `tools: ${r.tool_names.join(", ")}` : (r.stop_reason || "");
      const note = r.error_summary ? `${tools ? tools + " · " : ""}${r.error_summary}` : tools;
      const tr = document.createElement("tr");
      tr.innerHTML = `
        <td>${esc(ts)}</td>
        <td>${esc(r.protocol)}</td>
        <td>${esc(r.model)}</td>
        <td>${esc(r.backend)}</td>
        <td>${statusCell}</td>
        <td>${r.pending ? "…" : `${r.latency_ms}ms`}</td>
        <td>${r.input_tokens || 0}/${r.output_tokens || 0}</td>
        <td>${esc(note)}</td>
      `;
      body.appendChild(tr);
    }
  }

  async function loadState() {
    try {
      const st = await apiFetch("/api/ui/state");
      $("versionPill").textContent = `v${st.version}`;
      $("portsPill").textContent = `HTTP :${st.listeners.http_port} · MITM :${st.listeners.mitm_port}`;
      $("kpiReqs").textContent = String(st.telemetry.total_requests || 0);
      $("kpiActive").textContent = String(st.telemetry.active_requests || 0);
      $("kpiTokens").textContent = `${st.telemetry.total_input_tokens || 0} / ${st.telemetry.total_output_tokens || 0}`;
      const recent = (st.telemetry.recent || []).slice();
      const recentIds = new Set(recent.map((r) => r.id));
      const pending = requests.filter((r) => r.pending && !recentIds.has(r.id));
      requests = recent.concat(pending).slice(-200);
      renderPool(st.pool);
      renderTls(st.tls_diagnostics);
      renderRequests();
      return true;
    } catch (err) {
      setStatus("poolMsg", err.message, true);
      return false;
    }
  }

  function buildEditableConfig(cfg) {
    const editable = {
      pool: cfg.pool,
      sticky_ttl_secs: cfg.sticky_ttl_secs,
      default_cooldown_secs: cfg.default_cooldown_secs,
      quotas: cfg.quotas,
      aliases: cfg.aliases,
      vscode_lm: {
        url: cfg.vscode_lm.url,
        clear_token: false
      },
      local_preroute: cfg.local_preroute
        ? {
            enabled: cfg.local_preroute.enabled,
            url: cfg.local_preroute.url,
            model: cfg.local_preroute.model,
            clear_token: false,
            max_prompt_chars: cfg.local_preroute.max_prompt_chars,
            max_messages: cfg.local_preroute.max_messages,
            allow_tools: cfg.local_preroute.allow_tools,
            allow_structured: cfg.local_preroute.allow_structured,
            timeout_secs: cfg.local_preroute.timeout_secs
          }
        : null
    };
    return editable;
  }

  async function loadConfig() {
    try {
      const cfg = await apiFetch("/api/ui/config");
      $("configPathLabel").textContent = `(${cfg.config_path}${cfg.exists ? "" : " — not yet created"})`;
      $("cfgEditor").value = JSON.stringify(buildEditableConfig(cfg), null, 2);
      const notes = [];
      if (cfg.vscode_lm.token_configured) {
        notes.push("vscode_lm.token is configured (masked; preserved unless replaced or clear_token=true).");
      }
      if (cfg.local_preroute && cfg.local_preroute.token_configured) {
        notes.push("local_preroute.token is configured (masked).");
      }
      setStatus("cfgMsg", notes.join(" "), false);
    } catch (err) {
      setStatus("cfgMsg", err.message, true);
    }
  }

  function handleSseMessage(rawData) {
    try {
      const msg = JSON.parse(rawData);
      if (msg.type === "request_started") {
        requests.push(Object.assign({ pending: true }, msg));
        if (requests.length > 200) requests.shift();
        $("kpiReqs").textContent = String(Number($("kpiReqs").textContent || "0") + 1);
        $("kpiActive").textContent = String(Number($("kpiActive").textContent || "0") + 1);
        renderRequests();
      } else if (msg.type === "request_completed") {
        const idx = requests.findIndex((r) => r.id === msg.id);
        if (idx >= 0) requests[idx] = msg;
        else requests.push(msg);
        if (requests.length > 200) requests.shift();
        loadState();
      } else if (msg.type === "pool_updated") {
        renderPool(msg);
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

      $("sseDot").className = "dot ok";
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
        setStatus("poolMsg", unpin ? "Cleared backend pin." : `Pinned ${backend}.`, false);
      } else if (act === "drain") {
        const drained = btn.dataset.v === "true";
        const res = await apiFetch("/api/ui/pool/drain", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend, drained }),
        });
        renderPool(res.pool);
        setStatus("poolMsg", `${drained ? "Drained" : "Undrained"} ${backend}.`, false);
      } else if (act === "clear") {
        const res = await apiFetch("/api/ui/pool/clear-cooldown", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ backend }),
        });
        renderPool(res.pool);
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
    setTimeout(() => { btn.textContent = "Copy Fix"; }, 1200);
  });

  $("unpinBtn").addEventListener("click", async () => {
    try {
      const res = await apiFetch("/api/ui/pool/pin", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ backend: null }),
      });
      renderPool(res.pool);
      setStatus("poolMsg", "Cleared backend pin.", false);
    } catch (err) {
      setStatus("poolMsg", err.message, true);
    }
  });

  $("pingAllBtn").addEventListener("click", async () => {
    const buttons = Array.from(document.querySelectorAll('#poolList button[data-act="ping"]'));
    for (const btn of buttons) btn.click();
  });

  $("refreshBtn").addEventListener("click", () => { loadState(); loadConfig(); });
  $("reloadCfgBtn").addEventListener("click", loadConfig);
  $("filterInput").addEventListener("input", renderRequests);
  $("clearFeedBtn").addEventListener("click", () => { requests = []; renderRequests(); });

  $("saveCfgBtn").addEventListener("click", async () => {
    try {
      const parsed = JSON.parse($("cfgEditor").value);
      const res = await apiFetch("/api/ui/config", {
        method: "PUT",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(parsed),
      });
      if (res.config) {
        $("cfgEditor").value = JSON.stringify(buildEditableConfig(res.config), null, 2);
      }
      setStatus("cfgMsg", res.restart_note || "Saved config.json.", false);
    } catch (err) {
      setStatus("cfgMsg", err.message, true);
    }
  });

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

  $("tokenSaveBtn").addEventListener("click", () => {
    token = $("tokenInput").value.trim();
    startAuthenticatedSession();
  });

  startAuthenticatedSession();
})();
