// Custom notification popup. All text from HA is rendered with textContent only.
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const list = document.getElementById("list");
const expanded = new Set();

function el(tag, cls, text) {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text !== undefined) e.textContent = text;
  return e;
}

function send(msg) {
  invoke("engine_send", { msg }).catch((e) => console.error(e));
}

function render(view) {
  if (view && view.theme) document.documentElement.dataset.theme = view.theme;
  list.replaceChildren();
  const items = view ? view.items : [];
  // Newest first.
  for (const item of [...items].reverse()) {
    const li = el("li");
    const body = el("div", "body");
    body.appendChild(el("div", "title", item.title || "Home Assistant"));
    const msg = el("div", "message", item.message);
    if (!expanded.has(item.id)) msg.classList.add("clamped");
    body.appendChild(msg);
    const meta = el("div", "meta");
    meta.appendChild(el("span", "", item.received));
    body.appendChild(meta);
    li.appendChild(body);
    const close = el("button", "close", "×");
    close.title = "Dismiss";
    close.setAttribute("aria-label", "Dismiss");
    close.addEventListener("click", () => send({ type: "dismiss_popup_item", id: item.id }));
    li.appendChild(close);
    list.appendChild(li);
    // Offer "Show more" only when the text is actually cut off.
    if (msg.classList.contains("clamped") && msg.scrollHeight > msg.clientHeight + 1) {
      const more = el("button", "link", "Show more");
      more.addEventListener("click", () => {
        expanded.add(item.id);
        render(view);
      });
      meta.appendChild(more);
    }
  }
  if (items.length) {
    invoke("popup_rendered", { ids: items.map((i) => i.id), height: document.body.scrollHeight });
  }
}

document.getElementById("clear").addEventListener("click", () => send({ type: "clear_popup" }));

(async () => {
  await listen("engine://popup", (e) => render(e.payload));
  render(await invoke("get_popup"));
})();
