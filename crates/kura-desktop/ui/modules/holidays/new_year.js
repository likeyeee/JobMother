import { drawRadialDisc, drawStarGlint, layerForIndex, makeLogoGlintSvg } from "./engine.js";

export const usesSnowHeightfield = false;
export const logoAccessorySvg = makeLogoGlintSvg("ny", "#f6dfb0", "#d4a359");

const LAYERS = [
  { r0: 0.7, rSpan: 0.5, vy0: 9, vySpan: 9, vx0: 3, vxSpan: 5, freq0: 1.8, freqSpan: 1.4, a0: 0.28, aSpan: 0.22 },
  { r0: 1.4, rSpan: 0.9, vy0: 14, vySpan: 12, vx0: 4, vxSpan: 7, freq0: 2.2, freqSpan: 2.0, a0: 0.56, aSpan: 0.28 },
  { r0: 3.6, rSpan: 2.6, vy0: 16, vySpan: 12, vx0: 2, vxSpan: 6, freq0: 1.0, freqSpan: 0.8, a0: 0.16, aSpan: 0.14 },
];

export function spawnParticle(surface, index, total, scattered = false) {
  const layer = layerForIndex(index, total, 0.35);
  const c = LAYERS[layer];
  const h = surface.height || 58;
  return {
    layer,
    x: Math.random() * (surface.width || 240),
    y: scattered ? Math.random() * h : h + 6 + Math.random() * 8,
    r: c.r0 + Math.random() * c.rSpan,
    vy: -(c.vy0 + Math.random() * c.vySpan),
    vx: c.vx0 + Math.random() * c.vxSpan,
    twinkleFreq: c.freq0 + Math.random() * c.freqSpan,
    phase: Math.random() * Math.PI * 2,
    alpha: c.a0 + Math.random() * c.aSpan,
  };
}

export function stepParticle(p, dt, surface) {
  p.phase += dt * p.twinkleFreq;
  p.x += (p.vx + Math.sin(p.phase * 0.7) * 4) * dt;
  p.y += p.vy * dt;
  if (p.x > surface.width + 8) p.x = -6;
  if (p.x < -8) p.x = surface.width + 6;
  return p.y >= -10 && p.y <= surface.height + 16;
}

export function drawParticle(ctx, p, isDark) {
  const a = p.alpha * (0.62 + 0.38 * Math.sin(p.phase));
  if (p.layer === 0) {
    ctx.save();
    ctx.fillStyle = isDark ? `rgba(246,223,176,${a.toFixed(3)})` : `rgba(196,146,56,${(a * 0.9).toFixed(3)})`;
    ctx.beginPath();
    ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
    ctx.fill();
    ctx.restore();
    return;
  }
  if (p.layer === 1) {
    drawRadialDisc(ctx, p.x, p.y, p.r * 1.45, isDark
      ? [[0, `rgba(255,244,214,${a.toFixed(3)})`], [0.45, `rgba(246,223,176,${(a * 0.68).toFixed(3)})`], [1, "rgba(212,163,89,0)"]]
      : [[0, `rgba(255,248,226,${a.toFixed(3)})`], [0.5, `rgba(212,163,89,${(a * 0.72).toFixed(3)})`], [1, "rgba(180,128,42,0)"]]);
    return;
  }
  const bA = isDark ? a : a * 1.15;
  drawRadialDisc(ctx, p.x, p.y, p.r, [
    [0, `rgba(255,244,214,${(bA * 0.85).toFixed(3)})`],
    [0.65, `rgba(246,223,176,${(bA * 0.5).toFixed(3)})`],
    [1, "rgba(212,163,89,0)"],
  ]);
}

export function drawOverlay(ctx, surface, isDark) {
  if (surface.ledge !== "top") return;
  const y = surface.rimY + 0.5;
  const w = surface.width;
  const cx = w * (0.5 + 0.36 * Math.sin(surface.elapsed * 0.65));
  const half = Math.min(130, w * 0.38);

  ctx.save();
  const grad = ctx.createLinearGradient(cx - half, y, cx + half, y);
  grad.addColorStop(0, "rgba(212, 163, 89, 0)");
  grad.addColorStop(0.42, isDark ? "rgba(246, 223, 176, 0.55)" : "rgba(212, 163, 89, 0.45)");
  grad.addColorStop(0.5, isDark ? "rgba(255, 244, 214, 0.96)" : "rgba(245, 208, 130, 0.92)");
  grad.addColorStop(0.58, isDark ? "rgba(246, 223, 176, 0.55)" : "rgba(212, 163, 89, 0.45)");
  grad.addColorStop(1, "rgba(212, 163, 89, 0)");
  ctx.shadowColor = isDark ? "rgba(246, 223, 176, 0.36)" : "rgba(212, 163, 89, 0.30)";
  ctx.shadowBlur = 7;
  ctx.strokeStyle = grad;
  ctx.lineWidth = 1.6;
  ctx.beginPath();
  ctx.moveTo(Math.max(4, cx - half), y);
  ctx.lineTo(Math.min(w - 4, cx + half), y);
  ctx.stroke();
  ctx.restore();

  const tw = 0.65 + 0.35 * Math.sin(surface.elapsed * 2.4);
  const col = isDark ? `rgba(255,244,214,${(0.88 * tw).toFixed(3)})` : `rgba(212,163,89,${(0.82 * tw).toFixed(3)})`;
  ctx.save();
  ctx.shadowColor = isDark ? "rgba(246, 223, 176, 0.36)" : "rgba(212, 163, 89, 0.30)";
  ctx.shadowBlur = 4;
  drawStarGlint(ctx, cx, y, 2.6 * tw, col, 0.24);
  ctx.restore();
}
