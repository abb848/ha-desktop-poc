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
    else if (k.startsWith("on")) e.addEventListener(k.slice(2), v);
    else e.setAttribute(k, v);
  }
  for (const c of children) e.appendChild(c);
  return e;
}

function showError(message) {
  $("error-text").textContent = message;
  $("error").hidden = false;
}
$("error-close").addEventListener("click", () => ($("error").hidden = true));

function showPage(page, moduleId) {
  currentPage = moduleId ? `module:${moduleId}` : page;
  for (const s of document.querySelectorAll(".page")) s.hidden = true;
  $(`page-${page}`).hidden = false;
  for (const b of document.querySelectorAll(".nav-item")) {
    b.classList.toggle("active", (b.dataset.module ? `module:${b.dataset.module}` : b.dataset.page) === currentPage);
  }
  if (moduleId && state) {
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
      try {
        await invoke("set_module_enabled", { id: m.id, enabled: input.checked });
      } catch (e) {
        pendingModule.delete(m.id);
        showError(String(e));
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

let settingsDirty = false;
for (const id of ["ha_url", "desktop_name", "start_with_os", "keep_ui_ready"]) {
  $(id).addEventListener("input", () => (settingsDirty = true));
}

function renderSettings() {
  const s = state.settings;
  if (!settingsDirty) {
    $("ha_url").value = s.ha_url || "";
    $("desktop_name").value = s.desktop_name;
    $("start_with_os").checked = s.start_with_os;
    $("keep_ui_ready").checked = s.keep_ui_ready;
  }
  $("about").textContent = `Engine ${state.engine.version} (pid ${state.engine.pid}, ${state.engine.platform}) · Desktop id ${s.client_id}`;
}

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
  try {
    await invoke("update_settings", { patch });
  } catch (e) {
    $("save").disabled = false;
    $("save-status").textContent = "";
    showError(String(e));
  }
});

$("quit").addEventListener("click", async () => {
  $("quit").disabled = true;
  try {
    await invoke("quit");
  } catch (e) {
    $("quit").disabled = false;
    showError(String(e));
  }
});

function render() {
  if (!state) return;
  renderNav();
  renderModules();
  renderSettings();
  if (currentPage === "loading") showPage("modules");
  else if (currentPage.startsWith("module:")) {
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
  invoke("frontend_ready");
})();
