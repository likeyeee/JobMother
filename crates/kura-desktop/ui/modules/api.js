const tauriInvoke = () => window.__TAURI__?.core?.invoke;
const tauriListen = () => window.__TAURI__?.event?.listen;

export const isTauri = () => typeof tauriInvoke() === "function";

export async function invoke(command, args = {}) {
  const fn = tauriInvoke();
  if (!fn) return null;
  return fn(command, args);
}

export async function listenEvents(handler) {
  const fn = tauriListen();
  if (!fn) return () => {};
  return fn("kura:event", (ev) => handler(ev.payload));
}

export async function listenNativeDragDrop(handler) {
  const wv = window.__TAURI__?.webview?.getCurrentWebview?.();
  if (!wv || typeof wv.onDragDropEvent !== "function") return () => {};
  return wv.onDragDropEvent((ev) => {
    const p = ev?.payload || {};
    const phase = p.type === "enter" || p.type === "over" || p.type === "drop" || p.type === "leave" ? p.type : "";
    if (!phase) return;
    handler({
      phase,
      paths: Array.isArray(p.paths) ? p.paths : undefined,
      x: Number(p.position?.x) || 0,
      y: Number(p.position?.y) || 0,
      scaleFactor: window.devicePixelRatio || 1,
    });
  });
}

const WIN_METHODS = { minimize: 1, toggleMaximize: 1, close: 1, isMaximized: 1 };

export async function windowAction(cmd) {
  const win = window.__TAURI__?.window?.getCurrentWindow?.();
  return win && WIN_METHODS[cmd] ? win[cmd]() : false;
}
