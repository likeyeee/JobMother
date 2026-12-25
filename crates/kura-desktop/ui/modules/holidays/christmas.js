import { drawRadialDisc, drawStarGlint, layerForIndex, makeLogoGlintSvg } from "./engine.js";

export const usesSnowHeightfield = true;
export const logoAccessorySvg = makeLogoGlintSvg("xmas", "#93c5fd", "#e0f2fe");

const LAYERS = [
  { r0: 0.8, rSpan: 0.5, vy0: 10, vySpan: 8, vx0: -3, vxSpan: 6, amp0: 3, ampSpan: 5, freq0: 0.9, freqSpan: 0.8, a0: 0.32, aSpan: 0.2, pad: 8 },
  { r0: 1.6, rSpan: 0.9, vy0: 20, vySpan: 14, vx0: -5, vxSpan: 10, amp0: 5, ampSpan: 9, freq0: 1.3, freqSpan: 1.1, a0: 0.72, aSpan: 0.22, pad: 10 },
  { r0: 3.2, rSpan: 1.6, vy0: 28, vySpan: 14, vx0: -7, vxSpan: 14, amp0: 6, ampSpan: 10, freq0: 0.7, freqSpan: 0.7, a0: 0.16, aSpan: 0.14, pad: 12 },
];

export function spawnParticle(surface, index, total, scattered = false) {
  const layer = layerForIndex(index, total, 0.333);
  const c = LAYERS[layer];
  const r = c.r0 + Math.random() * c.rSpan;
  const h = surface.height || 58;
  const scatterH = layer === 1 && surface.ledge === "top" ? surface.rimY + 4 : h;
  return {
    layer,
    x: Math.random() * (surface.width || 240),
    y: scattered ? Math.random() * scatterH : -r - Math.random() * c.pad,
    r,
    vy: c.vy0 + Math.random() * c.vySpan,
    vx: c.vx0 + Math.random() * c.vxSpan,
    swayAmp: c.amp0 + Math.random() * c.ampSpan,
    swayFreq: c.freq0 + Math.random() * c.freqSpan,
    phase: Math.random() * Math.PI * 2,
    alpha: c.a0 + Math.random() * c.aSpan,
  };
}

export function stepParticle(p, dt, surface) {
  p.phase += dt * p.swayFreq;
  p.x += (p.vx + Math.sin(p.phase) * p.swayAmp) * dt;
  p.y += p.vy * dt;
  if (p.x < -8) p.x = surface.width + 6;
  if (p.x > surface.width + 8) p.x = -6;

  if (p.layer === 1 && surface.ledge === "top" && surface.heights && p.y >= surface.rimY - 0.8) {
    const normX = p.x / Math.max(1, surface.width);
    const idx = Math.max(0, Math.min(surface.heights.length - 1, Math.round(normX * (surface.heights.length - 1))));
    const snowY = surface.rimY - (surface.heights[idx] || 0);
    if (p.y >= snowY) {
      surface.deposit(normX, 0.34);
      if (Math.random() < 0.65) surface.spawnGlint(p.x, snowY);
      return false;
    }
  }
  return p.y <= surface.height + 10;
}

export function drawParticle(ctx, p, isDark) {
  if (p.layer === 0) {
    ctx.save();
    ctx.fillStyle = `${isDark ? "rgba(226, 238, 255," : "rgba(96, 152, 224,"} ${(isDark ? p.alpha : p.alpha * 0.92).toFixed(3)})`;
    ctx.beginPath();
    ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
    return;
  }
  if (p.layer === 1) {
    drawRadialDisc(ctx, p.x, p.y, p.r * 1.35, isDark
      ? [[0, `rgba(255,255,255,${p.alpha.toFixed(3)})`], [0.55, `rgba(219,234,254,${(p.alpha * 0.78).toFixed(3)})`], [1, "rgba(191,219,254,0)"]]
      : [[0, `rgba(255,255,255,${p.alpha.toFixed(3)})`], [0.5, `rgba(147,197,253,${(p.alpha * 0.85).toFixed(3)})`], [1, "rgba(96,165,250,0)"]]);
    return;
  }
  const bA = isDark ? p.alpha : p.alpha * 1.25;
  drawRadialDisc(ctx, p.x, p.y, p.r, isDark
    ? [[0, `rgba(240,248,255,${(bA * 0.9).toFixed(3)})`], [0.65, `rgba(147,197,253,${(bA * 0.55).toFixed(3)})`], [1, "rgba(147,197,253,0)"]]
    : [[0, `rgba(255,255,255,${(bA * 0.85).toFixed(3)})`], [0.55, `rgba(147,197,253,${(bA * 0.72).toFixed(3)})`], [1, "rgba(96,165,250,0)"]]);
}

export function drawOverlay(ctx, surface, isDark) {
  const heights = surface.heights;
  if (!heights || surface.ledge !== "top") return;
  const n = heights.length;
  const padX = 5;
  const span = Math.max(10, surface.width - padX * 2);
  const baseY = surface.rimY + 1.0;
  const xAt = (i) => padX + (i / (n - 1)) * span;
  const yAt = (i) => baseY - heights[i];

  const traceCrest = () => {
    for (let i = 1; i < n - 1; i++) {
      ctx.quadraticCurveTo(xAt(i), yAt(i), (xAt(i) + xAt(i + 1)) * 0.5, (yAt(i) + yAt(i + 1)) * 0.5);
    }
    ctx.lineTo(xAt(n - 1), yAt(n - 1));
  };

  ctx.save();
  ctx.beginPath();
  ctx.moveTo(xAt(0), baseY + 0.5);
  ctx.lineTo(xAt(0), yAt(0));
  traceCrest();
  ctx.lineTo(xAt(n - 1), baseY + 0.5);
  ctx.closePath();
  ctx.shadowColor = isDark ? "rgba(147, 197, 253, 0.30)" : "rgba(75, 130, 210, 0.38)";
  ctx.shadowBlur = 6;
  ctx.shadowOffsetY = 1.5;
  const fillGrad = ctx.createLinearGradient(0, baseY - 4.8, 0, baseY + 0.5);
  const stops = isDark
    ? [[0, "#f8fafc"], [0.65, "#e0f2fe"], [1, "rgba(191, 219, 254, 0.88)"]]
    : [[0, "#ffffff"], [0.68, "#eff6ff"], [1, "#dbeafe"]];
  for (const [o, c] of stops) fillGrad.addColorStop(o, c);
  ctx.fillStyle = fillGrad;
  ctx.fill();
  ctx.restore();

  ctx.save();
  ctx.beginPath();
  ctx.moveTo(xAt(0), yAt(0));
  traceCrest();
  ctx.lineWidth = 0.8;
  ctx.strokeStyle = isDark ? "rgba(255, 255, 255, 0.72)" : "rgba(147, 197, 253, 0.52)";
  ctx.stroke();
  ctx.restore();

  [0.22, 0.51, 0.79].forEach((frac, k) => {
    const idx = Math.round(frac * (n - 1));
    if ((heights[idx] || 0) < 0.7) return;
    const tw = Math.max(0, Math.sin(surface.elapsed * (1.8 + k * 0.45) + k * 2.3));
    if (tw < 0.25) return;
    const a = (tw * tw * (isDark ? 0.9 : 0.78)).toFixed(3);
    drawStarGlint(ctx, xAt(idx), yAt(idx), 1.6 + tw * 1.4,
      isDark ? `rgba(255,255,255,${a})` : `rgba(96,165,250,${a})`, 0.22);
  });
}
