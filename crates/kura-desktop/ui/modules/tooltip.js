export const TOOLTIP_OPEN_DELAY_MS = 220;
export const TOOLTIP_HANDOFF_WINDOW_MS = 300;
export const TOOLTIP_OFFSET = 6;
export const TOOLTIP_VIEWPORT_PAD = 8;

const SIDES = new Set(["top", "bottom", "left", "right"]);
const TONES = new Set(["default", "danger", "warn"]);
const OPPOSITE = { top: "bottom", bottom: "top", left: "right", right: "left" };
const SELECTOR = "[data-tip], [data-tip-when='overflow']";

export function resolveTooltipDelay({ isOpen = false, lastClosedAt = 0, now = Date.now(), openDelay = TOOLTIP_OPEN_DELAY_MS, handoffWindow = TOOLTIP_HANDOFF_WINDOW_MS } = {}) {
  if (isOpen) return 0;
  const elapsed = lastClosedAt > 0 ? now - lastClosedAt : -1;
  return elapsed >= 0 && elapsed <= handoffWindow ? 0 : openDelay;
}

export function computeTooltipPosition(anchor, tip, vp, preferred = "top", { offset = TOOLTIP_OFFSET, pad = TOOLTIP_VIEWPORT_PAD } = {}) {
  const pref = SIDES.has(preferred) ? preferred : "top";
  const place = (side) => {
    const cx = anchor.left + (anchor.width - tip.width) / 2;
    const cy = anchor.top + (anchor.height - tip.height) / 2;
    if (side === "bottom") return { x: cx, y: anchor.bottom + offset, over: Math.max(0, anchor.bottom + offset + tip.height - (vp.height - pad)) };
    if (side === "left") return { x: anchor.left - tip.width - offset, y: cy, over: Math.max(0, pad - (anchor.left - tip.width - offset)) };
    if (side === "right") return { x: anchor.right + offset, y: cy, over: Math.max(0, anchor.right + offset + tip.width - (vp.width - pad)) };
    return { x: cx, y: anchor.top - tip.height - offset, over: Math.max(0, pad - (anchor.top - tip.height - offset)) };
  };
  let side = pref;
  let pos = place(pref);
  if (pos.over > 0) {
    const alt = place(OPPOSITE[pref]);
    if (alt.over < pos.over) { side = OPPOSITE[pref]; pos = alt; }
  }
  const maxX = Math.max(pad, vp.width - tip.width - pad);
  const maxY = Math.max(pad, vp.height - tip.height - pad);
  return { x: Math.round(Math.min(Math.max(pos.x, pad), maxX)), y: Math.round(Math.min(Math.max(pos.y, pad), maxY)), side };
}

export function resolveTooltipSpec(el) {
  if (!el?.dataset) return null;
  const when = el.dataset.tipWhen || "";
  if (when === "overflow" && (el.scrollWidth || 0) <= (el.clientWidth || 0) + 1) return null;
  if (when === "collapsed") {
    const lbl = el.querySelector?.(".side-label");
    if (!el.closest?.(".sidebar.collapsed") && !(lbl && lbl.offsetWidth === 0 && lbl.offsetHeight === 0)) return null;
  }
  const text = (el.dataset.tip || (when === "overflow" ? el.textContent || "" : "")).trim();
  if (!text) return null;
  return {
    text,
    kbd: (el.dataset.tipKbd || "").trim(),
    side: SIDES.has(el.dataset.tipSide) ? el.dataset.tipSide : "top",
    tone: TONES.has(el.dataset.tipTone) ? el.dataset.tipTone : "default",
    multiline: text.length > 44 || text.includes("\n") || /^https?:\/\//i.test(text) || /[\\/].+[\\/]/.test(text),
  };
}

let tipEl = null, initialized = false, activeTarget = null, pendingTarget = null, openTimer = 0, isOpen = false, lastClosedAt = 0;

function renderTip(target, spec, instant) {
  if (!tipEl || !target?.isConnected) return hideGlobalTooltip({ resetHandoff: false });
  tipEl.textContent = "";
  const span = document.createElement("span");
  span.textContent = spec.text;
  tipEl.appendChild(span);
  if (spec.kbd) { const kbd = document.createElement("kbd"); kbd.textContent = spec.kbd; tipEl.appendChild(kbd); }
  tipEl.dataset.tone = spec.tone;
  tipEl.classList.toggle("is-multiline", spec.multiline);
  tipEl.classList.toggle("is-instant", !!instant);
  const pos = computeTooltipPosition(
    target.getBoundingClientRect(),
    { width: tipEl.offsetWidth, height: tipEl.offsetHeight },
    { width: window.innerWidth, height: window.innerHeight },
    spec.side,
  );
  tipEl.style.left = `${pos.x}px`;
  tipEl.style.top = `${pos.y}px`;
  tipEl.dataset.side = pos.side;
  if (!instant && !isOpen) void tipEl.offsetHeight;
  tipEl.setAttribute("aria-hidden", "false");
  tipEl.classList.add("is-open");
  activeTarget = target;
  isOpen = true;
}

export function hideGlobalTooltip({ resetHandoff = true } = {}) {
  if (openTimer) { clearTimeout(openTimer); openTimer = 0; }
  pendingTarget = null;
  lastClosedAt = resetHandoff ? 0 : (isOpen ? Date.now() : lastClosedAt);
  isOpen = false;
  activeTarget = null;
  if (tipEl) { tipEl.classList.remove("is-open", "is-instant"); tipEl.setAttribute("aria-hidden", "true"); }
}

export function refreshGlobalTooltip() {
  if (!isOpen || !activeTarget) return;
  if (!activeTarget.isConnected) return hideGlobalTooltip({ resetHandoff: true });
  const spec = resolveTooltipSpec(activeTarget);
  if (spec) renderTip(activeTarget, spec, true);
  else hideGlobalTooltip({ resetHandoff: false });
}

function scheduleShow(target) {
  const spec = resolveTooltipSpec(target);
  if (!spec) return hideGlobalTooltip({ resetHandoff: false });
  if ((target === activeTarget && isOpen) || (target === pendingTarget && openTimer)) return;
  const wasOpen = isOpen;
  const delay = resolveTooltipDelay({ isOpen: wasOpen, lastClosedAt, now: Date.now() });
  if (openTimer) { clearTimeout(openTimer); openTimer = 0; }
  pendingTarget = null;
  if (delay === 0) return renderTip(target, spec, true);
  pendingTarget = target;
  openTimer = setTimeout(() => {
    openTimer = 0;
    const t = pendingTarget;
    pendingTarget = null;
    if (!t?.isConnected) return;
    const fresh = resolveTooltipSpec(t);
    if (fresh) renderTip(t, fresh, false);
  }, delay);
}

export function initGlobalTooltip() {
  if (initialized || typeof document === "undefined") return;
  initialized = true;
  tipEl = document.createElement("div");
  tipEl.className = "k-tooltip";
  tipEl.setAttribute("role", "tooltip");
  tipEl.setAttribute("aria-hidden", "true");
  document.body.appendChild(tipEl);

  const dismiss = () => hideGlobalTooltip({ resetHandoff: true });
  document.addEventListener("pointerover", (ev) => {
    const target = ev.target?.closest?.(SELECTOR);
    if (!target) { if (isOpen || pendingTarget) hideGlobalTooltip({ resetHandoff: false }); return; }
    scheduleShow(target);
  });
  document.addEventListener("pointerout", (ev) => {
    const cur = activeTarget || pendingTarget;
    if (!cur) return;
    const next = ev.relatedTarget?.closest?.(SELECTOR);
    if (!next) hideGlobalTooltip({ resetHandoff: false });
  });
  document.addEventListener("focusin", (ev) => {
    const target = ev.target?.closest?.(SELECTOR);
    if (target?.matches?.(":focus-visible")) scheduleShow(target);
  });
  document.addEventListener("focusout", dismiss);
  for (const evName of ["pointerdown", "mousedown"]) document.addEventListener(evName, dismiss, true);
  for (const evName of ["wheel", "scroll"]) document.addEventListener(evName, dismiss, { capture: true, passive: true });
  document.addEventListener("keydown", (ev) => { if (ev.key === "Escape") dismiss(); }, true);
  window.addEventListener("blur", dismiss);
  window.addEventListener("resize", dismiss);
}
