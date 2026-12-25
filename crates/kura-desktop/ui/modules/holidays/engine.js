/**
 * Zero-dependency scoped canvas micro-ambient engine + shared optical draw primitives.
 */

import {
  MAX_PARTICLES_CAP,
  createSnowHeightfield,
  depositSnowFlake,
  relaxSnowHeightfield,
} from "../holiday_core.js";

const TOP_SKY_PX = 26;

export const layerForIndex = (index, total, farRatio = 0.333) =>
  index < Math.round(total * farRatio) ? 0 : index < Math.round(total * 0.8) ? 1 : 2;

export function makeLogoGlintSvg(modCls, c1, c2) {
  return `<svg class="holiday-logo-acc holiday-logo-acc--${modCls}" viewBox="0 0 14 14" width="12" height="12" aria-hidden="true"><path d="M9.5 1 10.3 3.7 13 4.5 10.3 5.3 9.5 8 8.7 5.3 6 4.5 8.7 3.7Z" fill="${c1}"/><path d="M3.2 7.2 3.7 8.8 5.3 9.3 3.7 9.8 3.2 11.4 2.7 9.8 1.1 9.3 2.7 8.8Z" fill="${c2}"/></svg>`;
}

export function drawStarGlint(ctx, x, y, s, color, ratio = 0.24) {
  ctx.save();
  ctx.translate(x, y);
  ctx.fillStyle = color;
  ctx.beginPath();
  ctx.moveTo(0, -s); ctx.lineTo(s * ratio, -s * ratio);
  ctx.lineTo(s, 0); ctx.lineTo(s * ratio, s * ratio);
  ctx.lineTo(0, s); ctx.lineTo(-s * ratio, s * ratio);
  ctx.lineTo(-s, 0); ctx.lineTo(-s * ratio, -s * ratio);
  ctx.closePath();
  ctx.fill();
  ctx.restore();
}

export function drawRadialDisc(ctx, x, y, radius, stops) {
  ctx.save();
  ctx.translate(x, y);
  const grad = ctx.createRadialGradient(0, 0, 0, 0, 0, radius);
  for (const [offset, color] of stops) grad.addColorStop(offset, color);
  ctx.fillStyle = grad;
  ctx.beginPath();
  ctx.arc(0, 0, radius, 0, Math.PI * 2);
  ctx.fill();
  ctx.restore();
}

export function createHolidayEngine(rootEl) {
  let activeModule = null;
  let state = { themeId: "none", renderMotion: false, particleBudget: 0 };
  let hoveredEl = null;
  let focusedEl = null;
  let currentHost = null;
  let currentLedge = "top";
  let canvas = null;
  let ctx = null;
  let particles = [];
  let glints = [];
  const snowMap = new WeakMap();
  let rafId = 0;
  let lastTs = 0;
  let elapsed = 0;
  let width = 0;
  let height = 0;
  let hostHeight = 0;
  let rimY = TOP_SKY_PX;

  const stopRaf = () => {
    if (rafId) { cancelAnimationFrame(rafId); rafId = 0; }
    lastTs = 0;
  };

  const detachCanvas = () => {
    stopRaf();
    particles = [];
    glints = [];
    if (canvas) { canvas.remove(); canvas = null; ctx = null; }
    if (currentHost) { currentHost.classList.remove("holiday-input-active"); currentHost = null; }
  };

  const isConnectedInput = (el) => Boolean(el?.isConnected && el.matches?.("[data-holiday-input]"));
  const pickTarget = () => (isConnectedInput(focusedEl) ? focusedEl : isConnectedInput(hoveredEl) ? hoveredEl : null);

  const getSnowHeights = (host) => {
    let h = snowMap.get(host);
    if (!h) { h = createSnowHeightfield(48); snowMap.set(host, h); }
    return h;
  };

  const syncCanvasSize = (host) => {
    if (!canvas || !ctx || !host) return false;
    const rect = host.getBoundingClientRect();
    if (rect.width < 24 || rect.height < 18) return false;
    const isTop = currentLedge === "top";
    const w = Math.max(1, Math.round(rect.width + (isTop ? 4 : 0)));
    const h = Math.max(1, Math.round(rect.height + (isTop ? TOP_SKY_PX : 0)));
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    if (w !== width || h !== height || canvas.width !== Math.round(w * dpr)) {
      width = w; height = h; hostHeight = Math.round(rect.height); rimY = isTop ? TOP_SKY_PX : 2;
      canvas.width = Math.round(w * dpr);
      canvas.height = Math.round(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    }
    return true;
  };

  const makeSurface = (host) => ({
    width, height, hostHeight, rimY, ledge: currentLedge, elapsed,
    heights: activeModule?.usesSnowHeightfield ? getSnowHeights(host) : null,
    deposit(normX, amount) {
      if (activeModule?.usesSnowHeightfield) depositSnowFlake(getSnowHeights(host), normX, amount);
    },
    spawnGlint(x, y) {
      if (glints.length < 10) glints.push({ x, y, age: 0, life: 0.28 + Math.random() * 0.14, r: 2.2 + Math.random() * 1.4 });
    },
  });

  const ensureParticles = (surface) => {
    const budget = Math.max(0, Math.min(MAX_PARTICLES_CAP, Number(state.particleBudget) || 0));
    if (!activeModule || budget === 0 || width <= 0 || height <= 0) { particles = []; return; }
    let guard = 0;
    while (particles.length < budget && guard++ < budget + 4) {
      particles.push(activeModule.spawnParticle(surface, particles.length, budget, true));
    }
    if (particles.length > budget) particles.length = budget;
  };

  const attachToHost = (host) => {
    const ledge = host?.dataset?.holidayLedge === "inset" ? "inset" : "top";
    if (currentHost === host && canvas && currentLedge === ledge) {
      syncCanvasSize(host);
      ensureParticles(makeSurface(host));
      return;
    }
    detachCanvas();
    if (!host) return;
    currentHost = host;
    currentLedge = ledge;
    currentHost.classList.add("holiday-input-active");
    canvas = document.createElement("canvas");
    canvas.className = `holiday-canvas holiday-canvas--${ledge}`;
    canvas.setAttribute("aria-hidden", "true");
    host.appendChild(canvas);
    ctx = canvas.getContext("2d");
    width = 0; height = 0;
    if (syncCanvasSize(host)) ensureParticles(makeSurface(host));
  };

  const tick = (ts) => {
    rafId = 0;
    if (!state.renderMotion || !activeModule || !currentHost || !ctx) return detachCanvas();
    if (!currentHost.isConnected) { focusedEl = null; hoveredEl = null; return detachCanvas(); }
    if (!syncCanvasSize(currentHost)) return detachCanvas();

    const dt = lastTs ? Math.min(0.05, Math.max(0.004, (ts - lastTs) / 1000)) : 0.016;
    lastTs = ts;
    elapsed += dt;
    const isDark = document.documentElement.dataset.theme === "dark";
    const surface = makeSurface(currentHost);
    if (surface.heights) relaxSnowHeightfield(surface.heights, dt);

    ctx.clearRect(0, 0, width, height);
    ensureParticles(surface);
    for (let i = 0; i < particles.length; i++) {
      if (!activeModule.stepParticle(particles[i], dt, surface)) {
        particles[i] = activeModule.spawnParticle(surface, i, particles.length, false);
      }
    }

    for (const p of particles) if (p.layer === 0) activeModule.drawParticle(ctx, p, isDark);
    activeModule.drawOverlay?.(ctx, surface, isDark);
    for (const p of particles) if (p.layer === 1) activeModule.drawParticle(ctx, p, isDark);
    for (let i = glints.length - 1; i >= 0; i--) {
      const g = glints[i];
      g.age += dt;
      if (g.age >= g.life) { glints.splice(i, 1); continue; }
      const p = g.age / g.life;
      const a = (Math.sin(p * Math.PI) * (isDark ? 0.92 : 0.78)).toFixed(3);
      drawStarGlint(ctx, g.x, g.y, g.r * (0.7 + 0.5 * Math.sin(p * Math.PI)),
        isDark ? `rgba(255, 255, 255, ${a})` : `rgba(186, 230, 253, ${a})`, 0.25);
    }
    for (const p of particles) if (p.layer === 2) activeModule.drawParticle(ctx, p, isDark);

    canvas.dataset.particles = String(particles.length);
    canvas.dataset.snowPeak = surface.heights ? Math.max(...surface.heights).toFixed(2) : "0";
    rafId = requestAnimationFrame(tick);
  };

  const update = () => {
    const target = pickTarget();
    if (!state.renderMotion || !activeModule || state.themeId === "none" || !target) return detachCanvas();
    attachToHost(target);
    if (!rafId) rafId = requestAnimationFrame(tick);
  };

  const onFocusIn = (ev) => { const h = ev.target?.closest?.("[data-holiday-input]"); if (h) { focusedEl = h; update(); } };
  const onFocusOut = (ev) => { focusedEl = ev.relatedTarget?.closest?.("[data-holiday-input]") || null; update(); };
  const onPointerOver = (ev) => { const h = ev.target?.closest?.("[data-holiday-input]"); if (h && h !== hoveredEl) { hoveredEl = h; update(); } };
  const onPointerOut = (ev) => {
    if (!hoveredEl || (ev.relatedTarget && hoveredEl.contains(ev.relatedTarget))) return;
    hoveredEl = ev.relatedTarget?.closest?.("[data-holiday-input]") || null;
    update();
  };

  rootEl.addEventListener("focusin", onFocusIn);
  rootEl.addEventListener("focusout", onFocusOut);
  rootEl.addEventListener("pointerover", onPointerOver);
  rootEl.addEventListener("pointerout", onPointerOut);

  return {
    setModule(mod) {
      if (activeModule === mod) return;
      detachCanvas();
      activeModule = mod || null;
      update();
    },
    applyState(nextState) {
      state = nextState || { themeId: "none", renderMotion: false, particleBudget: 0 };
      if (!state.renderMotion) return detachCanvas();
      const activeEl = document.activeElement?.closest?.("[data-holiday-input]") || null;
      if (activeEl) focusedEl = activeEl;
      update();
    },
    resyncAfterRender() {
      focusedEl = document.activeElement?.closest?.("[data-holiday-input]") || null;
      if (!isConnectedInput(hoveredEl)) hoveredEl = null;
      update();
    },
  };
}
