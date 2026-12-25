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

const WIN_METHODS = { minimize: 1, toggleMaximize: 1, close: 1, isMaximized: 1 };

export async function windowAction(cmd) {
  const win = window.__TAURI__?.window?.getCurrentWindow?.();
  return win && WIN_METHODS[cmd] ? win[cmd]() : false;
}
