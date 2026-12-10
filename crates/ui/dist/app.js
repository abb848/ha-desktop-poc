// Main window. Everything from the engine is rendered as plain text (textContent only).
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let state = null;
let currentPage = "loading";
let pendingModule = new Set();

function el(tag, props = {}, children = []) {
  const e = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "text") e.textContent = v;
    else if (k === "class") e.className = v;
    else e.setAttribute(k, v);
  }
  for (const c of children) e.appendChild(c);
  return e;
}

async function send(msg) {
  try {
    await invoke("engine_send", { msg });
    return true;
  } catch (e) {
    showError(String(e));
    return false;
  }
}

function showError(message) {
  $("error-text").textContent = message;
  $("error").hidden = false;
}
$("error-close").addEventListener("click", () => ($("error").hidden = true));

// Module pages built into the main window. Others get a placeholder.
const modulePages = { notifications: "notifications", "ha-ui": "ha-ui" };

// The HA UI page: a separate webview (in the ui process) is placed over #ha-frame.
let haVisible = false;
function reportHaBounds() {
  const r = $("ha-frame").getBoundingClientRect();
  invoke("ha_view_bounds", { visible: haVisible, x: r.left, y: r.top, width: r.width, height: r.height }).catch((e) => {
    $("ha-frame-message").textContent = String(e);
  });
}
new ResizeObserver(() => haVisible && reportHaBounds()).observe($("ha-frame"));

function setHaVisible(v) {
  document.querySelector("main").classList.toggle("bleed", v);
  if (v === haVisible) {
    if (v) reportHaBounds();
    return;
  }
  haVisible = v;
  if (v) $("ha-frame-message").textContent = "Loading Home Assistant…";
  reportHaBounds();
}
// The window starts hidden; place the HA view again once it is shown.
document.addEventListener("visibilitychange", () => haVisible && !document.hidden && reportHaBounds());
window.addEventListener("focus", () => haVisible && reportHaBounds());

function showPage(page, moduleId) {
  currentPage = moduleId ? `module:${moduleId}` : page;
  const section = page.startsWith("plugin:") ? "plugin" : moduleId && modulePages[moduleId] ? modulePages[moduleId] : page;
  for (const s of document.querySelectorAll(".page")) s.hidden = true;
  $(`page-${section}`).hidden = false;
  setHaVisible(section === "ha-ui");
  for (const b of document.querySelectorAll(".nav-item")) {
    const key = b.dataset.module ? `module:${b.dataset.module}` : b.dataset.page;
    b.classList.toggle("active", key === currentPage);
  }
  if (section === "plugin") renderPluginPage();
  if (moduleId && !modulePages[moduleId] && state) {
    const m = state.modules.find((x) => x.id === moduleId);
    $("module-title").textContent = m ? m.name : moduleId;
    $("module-body").textContent = "This module's page is built in a later phase.";
  }
}

for (const b of document.querySelectorAll(".nav-item[data-page]")) {
  b.addEventListener("click", () => showPage(b.dataset.page));
}

function renderNav() {
  const list = $("nav-modules");
  list.replaceChildren();
  for (const m of state.modules.filter((x) => x.enabled)) {
    const b = el("button", { class: "nav-item", text: m.name });
    b.dataset.module = m.id;
    b.addEventListener("click", () => showPage("module", m.id));
    list.appendChild(el("li", {}, [b]));
  }
  // Pages added by running plugins.
  for (const p of state.plugins) {
    for (const page of p.pages) {
      const key = `plugin:${p.id}:${page.id}`;
      const b = el("button", { class: "nav-item", text: page.title || p.name });
      b.dataset.page = key;
      b.addEventListener("click", () => showPage(key));
      list.appendChild(el("li", {}, [b]));
    }
  }
}

// ---- plugin pages (declarative; drawn with the app's own components) ----

function findPluginPage() {
  if (!currentPage.startsWith("plugin:") || !state) return null;
  const [, pid, pageId] = currentPage.split(":");
  const p = state.plugins.find((x) => x.id === pid);
  const page = p && p.pages.find((x) => x.id === pageId);
  return page ? { p, page } : null;
}

function renderPluginPage() {
  const root = $("plugin-page");
  const found = findPluginPage();
  root.replaceChildren();
  if (!found) return;
  const { p, page } = found;
  const action = (widget, toggled) =>
    send({ type: "plugin_ui_action", plugin: p.id, page: page.id, widget, toggled: toggled === undefined ? null : toggled });
  root.appendChild(el("p", { class: "muted small", text: `From the plugin "${p.name}"` }));
  for (const w of page.widgets) {
    switch (w.type) {
      case "heading":
        root.appendChild(el("h1", { text: w.text }));
        break;
      case "text":
        root.appendChild(el("p", { text: w.text }));
        break;
      case "note":
        root.appendChild(el("p", { class: "muted", text: w.text }));
        break;
      case "value":
        root.appendChild(el("div", { class: "kv" }, [el("span", { class: "k", text: w.label }), el("span", { class: "v", text: w.value })]));
        break;
      case "toggle": {
        const input = el("input", { type: "checkbox", "aria-label": w.label });
        input.checked = w.on;
        input.disabled = !w.enabled;
        input.addEventListener("change", () => action(w.id, input.checked));
        root.appendChild(el("div", { class: "kv" }, [el("span", { class: "k", text: w.label }), el("label", { class: "switch" }, [input, el("span")])]));
        break;
      }
      case "button": {
        const b = el("button", { text: w.label });
        b.disabled = !w.enabled;
        b.addEventListener("click", () => action(w.id));
        root.appendChild(el("div", { class: "row" }, [b]));
        break;
      }
      case "list":
        root.appendChild(el("ul", {}, w.items.map((i) => el("li", { text: i }))));
        break;
    }
  }
}

// ---- plugin manager ----

$("repo-form").addEventListener("submit", (ev) => {
  ev.preventDefault();
  const url = $("repo-url").value.trim();
  if (url) send({ type: "plugin_fetch_repo", url });
});

function mb(n) {
  return `${(n / 1e6).toFixed(1)} MB`;
}

function renderRepo() {
  const root = $("repo-result");
  root.replaceChildren();
  const r = state.plugin_repo;
  $("repo-fetch").disabled = !!(r && r.busy);
  if (!r) return;
  if (r.busy) return root.appendChild(el("p", { class: "muted", text: `Looking up ${r.url}…` }));
  if (r.error) return root.appendChild(el("div", { class: "status bad", text: r.error }));
  const installing = state.plugin_install && ["downloading", "verifying", "installing"].includes(state.plugin_install.phase);
  for (const p of r.plugins) {
    const card = el("div", { class: "plugin offer" });
    card.appendChild(el("div", { class: "name", text: `${p.name} ${p.version}` }));
    if (p.description) card.appendChild(el("p", { class: "muted", text: p.description }));
    card.appendChild(el("p", { class: "muted small", text: `From ${r.url}` }));
    if (p.problem) {
      card.appendChild(el("div", { class: "status bad", text: `Can't be installed: ${p.problem}` }));
    } else {
      card.appendChild(el("p", { text: "If you install it, this plugin will be able to:" }));
      card.appendChild(el("ul", { class: "perms" }, p.permissions.map((x) => el("li", {}, [el("span", { text: `• ${x.text}` })]))));
      card.appendChild(el("p", { class: "muted small", text: "It can't see your Home Assistant token or address, your files, or the network." }));
      const label = p.installed_version ? (p.installed_version === p.version ? "Approve and reinstall" : `Approve and update from ${p.installed_version}`) : "Approve and install";
      const b = el("button", { class: "primary", text: label });
      b.disabled = installing;
      b.addEventListener("click", () => send({ type: "plugin_install", plugin: p.id }));
      card.appendChild(el("div", { class: "row" }, [b]));
    }
    root.appendChild(card);
  }
}

function renderInstall() {
  const root = $("install-progress");
  root.replaceChildren();
  const i = state.plugin_install;
  if (!i) return;
  const words = {
    downloading: i.total ? `Downloading ${i.name}: ${mb(i.received)} of ${mb(i.total)}` : `Downloading ${i.name}: ${mb(i.received)}`,
    verifying: `Checking ${i.name} against the manifest…`,
    installing: `Installing ${i.name}…`,
    done: `${i.name} is installed. Set it up below.`,
    failed: `Installing ${i.name} failed: ${i.error}`,
  };
  const cls = i.phase === "failed" ? "status bad" : i.phase === "done" ? "status ok" : "status";
  const box = el("div", { class: cls, text: words[i.phase] });
  root.appendChild(box);
  if (i.phase === "downloading" && i.total) {
    const bar = el("progress", { max: String(i.total), value: String(i.received) });
    root.appendChild(bar);
  }
}

const statusWords = {
  starting: "Starting…",
  running: "Running",
  disabled: "Off",
  failed: "Failed",
  needs_approval: "Needs your approval",
};
const drafts = {}; // plugin id -> { setting key -> typed value }

function renderPlugins() {
  const list = $("plugin-list");
  // Don't rebuild while the user is typing in a settings field.
  if (list.contains(document.activeElement) && document.activeElement.tagName === "INPUT") return;
  list.replaceChildren();
  if (!state.plugins.length) list.appendChild(el("li", { class: "muted", text: "No plugins installed." }));
  const entityList = el("datalist", { id: "entity-ids" }, state.entity_ids.map((e) => el("option", { value: e })));
  list.appendChild(entityList);
  for (const p of state.plugins) {
    const card = el("li", { class: "plugin" });
    const enabled = p.status !== "disabled";
    const sw = el("input", { type: "checkbox", "aria-label": `Enable ${p.name}` });
    sw.checked = enabled;
    sw.addEventListener("change", () => send({ type: "plugin_set_enabled", plugin: p.id, enabled: sw.checked }));
    card.appendChild(
      el("div", { class: "head" }, [
        el("div", { class: "text" }, [
          el("div", { class: "name", text: `${p.name} ${p.version}` }),
          el("div", { class: `muted status-${p.status}`, text: statusWords[p.status] + (p.load_ms ? ` · started in ${Math.round(p.load_ms)} ms` : "") }),
        ]),
        el("label", { class: "switch" }, [sw, el("span")]),
      ]),
    );
    if (p.description) card.appendChild(el("p", { class: "muted", text: p.description }));
    if (p.source) card.appendChild(el("p", { class: "muted small", text: `From ${p.source}` }));
    if (p.error) card.appendChild(el("div", { class: "status bad", text: `Stopped because of an error: ${p.error}` }));

    card.appendChild(el("h2", { text: "Permissions" }));
    const perms = el("ul", { class: "perms" });
    for (const perm of p.permissions) {
      const row = el("li", {}, [el("span", { class: perm.granted ? "" : "muted", text: (perm.granted ? "✓ " : "✗ ") + perm.text })]);
      if (perm.granted) {
        const b = el("button", { class: "small-btn", text: "Revoke" });
        b.addEventListener("click", () => send({ type: "plugin_revoke", plugin: p.id, permission: perm.raw }));
        row.appendChild(b);
      }
      perms.appendChild(row);
    }
    card.appendChild(perms);
    if (p.status === "needs_approval") {
      const b = el("button", { class: "primary", text: "Approve these permissions" });
      b.addEventListener("click", () => send({ type: "plugin_approve", plugin: p.id }));
      card.appendChild(el("div", { class: "row" }, [b]));
    }

    if (p.settings.length) {
      card.appendChild(el("h2", { text: "Settings" }));
      const d = (drafts[p.id] = drafts[p.id] || {});
      for (const f of p.settings) {
        const input = el("input", { type: "text" });
        if (f.kind === "entity") {
          input.setAttribute("list", "entity-ids");
          input.placeholder = f.domains.length ? `${f.domains.join(", ")} entity` : "entity id";
        }
        input.value = d[f.key] !== undefined ? d[f.key] : f.value;
        input.addEventListener("input", () => (d[f.key] = input.value));
        card.appendChild(el("label", {}, [document.createTextNode(f.label), input]));
      }
      const save = el("button", { text: "Save settings" });
      save.addEventListener("click", () => {
        const values = {};
        for (const f of p.settings) values[f.key] = d[f.key] !== undefined ? d[f.key] : f.value;
        delete drafts[p.id];
        send({ type: "plugin_save_settings", plugin: p.id, values });
      });
      card.appendChild(el("div", { class: "row" }, [save]));
    }

    const remove = el("button", { class: "danger-btn", text: "Remove plugin" });
    remove.addEventListener("click", () => {
      if (confirm(`Remove ${p.name}? Its settings and storage are deleted.`)) send({ type: "plugin_remove", plugin: p.id });
    });
    card.appendChild(el("div", { class: "row" }, [remove]));

    if (p.log.length) {
      const det = el("details", {}, [el("summary", { text: `Log (${p.log.length})` }), el("pre", { class: "log", text: p.log.join("\n") })]);
      card.appendChild(det);
    }
    list.appendChild(card);
  }
}

function renderModules() {
  const list = $("module-list");
  list.replaceChildren();
  for (const m of state.modules) {
    const input = el("input", { type: "checkbox", "aria-label": `Enable ${m.name}` });
    input.checked = m.enabled;
    input.disabled = pendingModule.has(m.id);
    input.addEventListener("change", async () => {
      pendingModule.add(m.id);
      input.disabled = true;
      if (!(await send({ type: "set_module_enabled", id: m.id, enabled: input.checked }))) {
        pendingModule.delete(m.id);
        render();
      }
    });
    const sw = el("label", { class: "switch" }, [input, el("span")]);
    list.appendChild(
      el("li", {}, [
        el("div", { class: "text" }, [el("div", { class: "name", text: m.name }), el("div", { class: "muted", text: m.description })]),
        sw,
      ]),
    );
  }
}

// ---- settings ----

let settingsDirty = false;
for (const id of ["ha_url", "desktop_name", "start_with_os", "keep_ui_ready"]) {
  $(id).addEventListener("input", () => (settingsDirty = true));
}

function renderSettings() {
  const s = state.settings;
  document.documentElement.dataset.theme = s.theme;
  $("theme").value = s.theme;
  if (!settingsDirty) {
    $("ha_url").value = s.ha_url || "";
    $("desktop_name").value = s.desktop_name;
    $("start_with_os").checked = s.start_with_os;
    $("keep_ui_ready").checked = s.keep_ui_ready;
  }
  $("about").textContent = `Engine ${state.engine.version} (pid ${state.engine.pid}, ${state.engine.platform}) · Desktop id ${s.client_id}`;
}

// The theme applies at once, without Save.
$("theme").addEventListener("change", () => {
  document.documentElement.dataset.theme = $("theme").value;
  send({ type: "update_settings", patch: { theme: $("theme").value } });
});

$("settings-form").addEventListener("submit", async (ev) => {
  ev.preventDefault();
  $("save").disabled = true;
  $("save-status").textContent = "Saving…";
  const patch = {
    ha_url: $("ha_url").value,
    desktop_name: $("desktop_name").value,
    start_with_os: $("start_with_os").checked,
    keep_ui_ready: $("keep_ui_ready").checked,
  };
  settingsDirty = false;
  if (!(await send({ type: "update_settings", patch }))) {
    $("save").disabled = false;
    $("save-status").textContent = "";
  }
});

// ---- connection and sign-in ----

const statusText = {
  not_configured: ["", "Enter the Home Assistant address above and save it."],
  signed_out: ["warn", "Not signed in."],
  signed_out_by_ha: ["bad", "This desktop was signed out from Home Assistant."],
  signing_in: ["warn", "Signing in…"],
  connecting: ["warn", "Connecting…"],
  connected: ["ok", "Connected."],
  disconnected: ["warn", "Not connected."],
  error: ["bad", "Stopped."],
};

function renderHa() {
  const ha = state.ha;
  const [cls, text] = statusText[ha.status] || ["", ha.status];
  const lines = [text];
  if (ha.detail && ha.detail !== text) lines.push(ha.detail);
  if (ha.status === "connected") {
    if (ha.device_name) lines.push(`Device in Home Assistant: ${ha.device_name}`);
    if (ha.ha_version) lines.push(`Home Assistant ${ha.ha_version}`);
  }
  if (ha.method) lines.push(ha.method === "browser" ? "Signed in with the browser." : "Signed in with a long-lived token.");
  if (ha.status === "signing_in" && ha.sign_in_url) lines.push(`If your browser didn't open, copy this address into it:\n${ha.sign_in_url}`);
  $("ha-status").className = `status ${cls}`;
  $("ha-status").textContent = lines.join("\n");

  const signedIn = !!ha.method;
  const signingIn = ha.status === "signing_in";
  const haveUrl = !!state.settings.ha_url;
  $("signin-browser").hidden = signedIn || signingIn;
  $("signin-browser").disabled = !haveUrl;
  $("signin-browser").textContent = ha.status === "signed_out_by_ha" ? "Sign in again" : "Sign in with browser";
  $("signin-cancel").hidden = !signingIn;
  $("signout").hidden = !signedIn;
  $("token-box").hidden = signedIn || !haveUrl;
}

$("signin-browser").addEventListener("click", () => send({ type: "sign_in_browser" }));
$("signin-cancel").addEventListener("click", () => send({ type: "cancel_sign_in" }));
$("signout").addEventListener("click", () => send({ type: "sign_out" }));
$("signin-token").addEventListener("click", async () => {
  const token = $("token").value.trim();
  if (!token) return;
  if (await send({ type: "sign_in_token", token })) {
    $("token").value = "";
    $("token-box").open = false;
  }
});

// ---- notifications page ----

function renderNotifications() {
  const n = state.notifications;
  const entity = state.ha.notify_entity;
  $("notify-target").textContent = entity
    ? `Send notifications to this desktop with the notify.send_message action on ${entity}.`
    : "Connect to Home Assistant to receive notifications.";
  for (const r of document.querySelectorAll("input[name=style]")) r.checked = r.value === n.style;
  $("popup_take_focus").checked = n.popup_take_focus;
  $("popup_always_on_top").checked = n.popup_always_on_top;
  if (document.activeElement !== $("popup_seconds")) $("popup_seconds").value = n.popup_seconds;
  $("popup-options").hidden = n.style !== "custom";
  $("pause-status").textContent = n.paused ? `Paused ${n.paused}. Notifications are received but not shown.` : "Not paused.";
  $("resume").hidden = !n.paused;
  for (const b of document.querySelectorAll("button.pause")) b.hidden = !!n.paused;

  const list = $("recent");
  list.replaceChildren();
  if (!n.recent.length) list.appendChild(el("li", { class: "muted", text: "Nothing received yet." }));
  for (const r of n.recent) {
    list.appendChild(
      el("li", {}, [
        el("div", { class: "head" }, [el("span", { class: "t", text: r.title || "" }), el("span", { class: "tag", text: `${r.received} · ${r.outcome}` })]),
        el("div", { class: "msg", text: r.message }),
      ]),
    );
  }
}

for (const r of document.querySelectorAll("input[name=style]")) {
  r.addEventListener("change", () => send({ type: "update_notifications", patch: { style: r.value } }));
}
for (const id of ["popup_take_focus", "popup_always_on_top"]) {
  $(id).addEventListener("change", () => send({ type: "update_notifications", patch: { [id]: $(id).checked } }));
}
$("popup_seconds").addEventListener("change", () => {
  const v = Math.round(Number($("popup_seconds").value));
  if (!Number.isFinite(v) || v < 0 || v > 3600) {
    showError("Enter a number of seconds from 0 to 3600.");
    return;
  }
  send({ type: "update_notifications", patch: { popup_seconds: v } });
});
for (const b of document.querySelectorAll("button.pause")) {
  b.addEventListener("click", () => send({ type: "pause_notifications", pause: b.dataset.pause }));
}
$("resume").addEventListener("click", () => send({ type: "resume_notifications" }));
$("test-notification").addEventListener("click", () => send({ type: "test_notification" }));

// ---- quit and rendering ----

$("quit").addEventListener("click", async () => {
  $("quit").disabled = true;
  if (!(await send({ type: "quit" }))) $("quit").disabled = false;
});

function render() {
  if (!state) return;
  renderNav();
  renderModules();
  renderSettings();
  renderHa();
  renderNotifications();
  renderPlugins();
  renderRepo();
  renderInstall();
  if (currentPage === "loading") {
    // Like HA itself: open on Home Assistant when the module is on and an address is set.
    const haOn = state.modules.some((m) => m.id === "ha-ui" && m.enabled) && state.settings.ha_url;
    if (haOn) showPage("module", "ha-ui");
    else showPage(state.ha.status === "connected" ? "modules" : "settings");
  } else if (currentPage.startsWith("plugin:")) {
    showPage(findPluginPage() ? currentPage : "plugins");
  } else if (currentPage.startsWith("module:")) {
    const id = currentPage.slice(7);
    if (state.modules.some((m) => m.id === id && m.enabled)) showPage("module", id);
    else showPage("modules");
  } else showPage(currentPage);
}

function onState(s) {
  state = s;
  pendingModule = new Set();
  $("save").disabled = false;
  if ($("save-status").textContent === "Saving…") $("save-status").textContent = "Saved";
  render();
}

(async () => {
  await listen("engine://state", (e) => onState(e.payload));
  await listen("engine://error", (e) => {
    $("save-status").textContent = "";
    showError(e.payload.message);
  });
  const s = await invoke("get_state");
  if (s) onState(s);
  // The window is created hidden, so animation frames may not run yet: report ready
  // as soon as the page has rendered its content.
  await invoke("frontend_ready");
  if (haVisible) reportHaBounds();
})();
