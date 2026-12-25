(() => {
  const DURATION = 2250;
  if (new URLSearchParams(window.location.search).get("bar") === "1") document.body.classList.add("show-bar");

  const $ = (id) => document.getElementById(id);
  const els = {
    iconRoot: $("jm-icon-root"),
    creaseLine: $("jm-crease-line"),
    creaseSpark: $("jm-crease-spark"),
    underbelly: $("jm-underbelly"),
    keelShadowWrap: $("jm-keel-shadow-wrap"),
    blueKeelWrap: $("jm-blue-keel-wrap"),
    blueShade: $("jm-blue-shade"),
    bellyFoldWrap: $("jm-belly-fold-wrap"),
    bellySheen: $("jm-belly-sheen"),
    leftAssembly: $("jm-left-assembly"),
    leftWingRecoil: $("jm-left-wing-recoil"),
    leftSheen: $("jm-left-sheen"),
    upperNoseRecoil: $("jm-upper-nose-recoil"),
    noseSeam: $("jm-nose-seam"),
    preFoxLeft: $("jm-pre-fox-left"),
    preLeftSheen: $("jm-pre-left-sheen"),
    rightAssembly: $("jm-right-assembly"),
    rightWingRecoil: $("jm-right-wing-recoil"),
    rightSheen: $("jm-right-sheen"),
    preFoxRight: $("jm-pre-fox-right"),
    preRightSheen: $("jm-pre-right-sheen"),
    foxHeadWrap: $("jm-fox-head-wrap"),
    foxSheen: $("jm-fox-sheen"),
    chestSeam: $("jm-chest-seam"),
    popupFlash: $("jm-popup-flash"),
    loader: $("splash-loader"),
    letters: Array.from({ length: 9 }, (_, i) => $("jm-letter-" + i)),
  };

  const clamp = (v, a = 0, b = 1) => Math.max(a, Math.min(b, v));
  const norm = (t, t0, t1) => clamp((t - t0) / (t1 - t0));
  const lerp = (a, b, p) => a + (b - a) * p;
  const easeOutCubic = (p) => 1 - (1 - p) ** 3;
  const easeOutQuint = (p) => 1 - (1 - p) ** 5;
  const easeInOutCubic = (p) => (p < 0.5 ? 4 * p * p * p : 1 - ((-2 * p + 2) ** 3) / 2);
  const smoothstep = (e0, e1, x) => { const t = clamp((x - e0) / (e1 - e0)); return t * t * (3 - 2 * t); };
  const easeOutBack = (p, s = 1.45) => 1 + (s + 1) * (p - 1) ** 3 + s * (p - 1) ** 2;
  const springPulse = (p, freq = 1.2, decay = 3.8) =>
    p > 0 && p < 1 ? Math.sin(p * Math.PI * 2 * freq) * Math.exp(-decay * p) * Math.sin(p * Math.PI) : 0;
  const popSpring = (p) => (p <= 0 ? 0 : p >= 1 ? 1 : lerp(1 - Math.exp(-4.6 * p) * Math.cos(7.2 * p), 1, smoothstep(0.84, 1, p)));
  const foldAxis = (px, py, angleDeg, sy, rotDeg = 0) => {
    const sY = Math.abs(sy) < 0.0005 ? 0.0005 : sy;
    return `translate(${px} ${py}) rotate(${(angleDeg + rotDeg).toFixed(3)}) scale(1.0000 ${sY.toFixed(4)}) rotate(${(-angleDeg).toFixed(3)}) translate(${-px} ${-py})`;
  };
  const rotAt = (px, py, deg) => (Math.abs(deg) < 0.001 ? "" : `rotate(${deg.toFixed(3)} ${px} ${py})`);

  function applyFold(el, p, px, py, angle, overshoot) {
    el.setAttribute("opacity", p > 0.005 ? "1" : "0");
    if (p >= 1) el.removeAttribute("transform");
    else el.setAttribute("transform", foldAxis(px, py, angle, p <= 0 ? 0 : easeOutBack(p, overshoot)));
  }

  function applyGlint(el, p, from, to, peak, easeFn) {
    if (p > 0 && p < 1) {
      el.setAttribute("stroke-dashoffset", lerp(from, to, easeFn(p)).toFixed(1));
      el.setAttribute("opacity", (Math.sin(p * Math.PI) * peak).toFixed(3));
    } else {
      el.setAttribute("opacity", "0");
    }
  }

  const letterDelay = [92, 62, 30, 0, 28, 58, 88, 114, 138];

  function renderAt(t) {
    const ms = clamp(t, 0, DURATION);
    const liftFold = easeOutCubic(norm(ms, 310, 860)) * -9;
    const globalY = lerp(liftFold, 0, easeInOutCubic(norm(ms, 1400, 2140)))
      + Math.sin(norm(ms, 860, 975) * Math.PI) * 5.5
      + Math.sin(norm(ms, 965, 1600) * Math.PI) * -7.5;
    const globalRot = Math.sin(norm(ms, 860, 975) * Math.PI) * 1.15 - Math.sin(norm(ms, 970, 1550) * Math.PI) * 0.95;

    if (ms >= 2160) els.iconRoot.removeAttribute("transform");
    else els.iconRoot.setAttribute("transform", `translate(0 ${globalY.toFixed(2)}) rotate(${globalRot.toFixed(3)} 1040 860)`);

    const pLineIn = easeOutQuint(norm(ms, 0, 345));
    const drawn = 822 * pLineIn;
    const sideGap = (822 - drawn) / 2;
    els.creaseLine.setAttribute("stroke-dasharray", `0 ${sideGap.toFixed(1)} ${drawn.toFixed(1)} ${sideGap.toFixed(1)}`);
    els.creaseLine.setAttribute("stroke-dashoffset", "0");
    els.creaseLine.setAttribute("opacity", (pLineIn > 0.01 ? 1 - smoothstep(420, 560, ms) : 0).toFixed(3));
    applyGlint(els.creaseSpark, norm(ms, 165, 455), 220, -760, 0.85, easeInOutCubic);

    const pLeftFold = norm(ms, 300, 805);
    applyFold(els.leftAssembly, pLeftFold, 1180, 735, -43.78, 0.82);
    const leftSheen = (Math.sin(norm(ms, 340, 795) * Math.PI) * 0.65).toFixed(3);
    els.leftSheen.setAttribute("opacity", leftSheen);
    els.preLeftSheen.setAttribute("opacity", leftSheen);

    const pRightFold = norm(ms, 326, 830);
    applyFold(els.rightAssembly, pRightFold, 1180, 735, -43.78, 0.82);
    const rightSheen = (Math.sin(norm(ms, 360, 815) * Math.PI) * 0.6).toFixed(3);
    els.rightSheen.setAttribute("opacity", rightSheen);
    els.preRightSheen.setAttribute("opacity", rightSheen);

    const pBlueFold = norm(ms, 425, 855);
    applyFold(els.blueKeelWrap, pBlueFold, 962, 942, -44.62, 1.12);
    els.blueShade.setAttribute("opacity", ((1 - easeOutCubic(pBlueFold)) * 0.52).toFixed(3));

    const pBellyFold = norm(ms, 465, 870);
    applyFold(els.bellyFoldWrap, pBellyFold, 962, 942, -44.3, 0.92);
    els.bellySheen.setAttribute("opacity", (Math.sin(pBellyFold * Math.PI) * 0.45).toFixed(3));

    applyFold(els.keelShadowWrap, norm(ms, 530, 890), 855, 1114, -72.8, 0.96);
    els.noseSeam.setAttribute("opacity", pLeftFold > 0.96 && pRightFold > 0.96 ? "1" : "0");
    applyGlint(els.popupFlash, norm(ms, 920, 1185), 520, -520, 0.68, easeOutCubic);

    const pLeftClear = norm(ms, 935, 1035);
    if (pLeftClear <= 0) { els.preFoxLeft.setAttribute("opacity", "1"); els.preFoxLeft.removeAttribute("transform"); }
    else if (pLeftClear >= 1) els.preFoxLeft.setAttribute("opacity", "0");
    else {
      els.preFoxLeft.setAttribute("transform", foldAxis(1068, 725, -43.78, Math.max(0.001, 1 - easeOutCubic(pLeftClear))));
      els.preFoxLeft.setAttribute("opacity", (1 - smoothstep(0.45, 1, pLeftClear)).toFixed(3));
    }

    const pRightClear = norm(ms, 940, 1105);
    if (pRightClear <= 0) { els.preFoxRight.setAttribute("opacity", "1"); els.preFoxRight.removeAttribute("transform"); }
    else if (pRightClear >= 1) els.preFoxRight.setAttribute("opacity", "0");
    else {
      const c = easeOutCubic(pRightClear);
      els.preFoxRight.setAttribute("transform", `translate(${lerp(0, 195, c).toFixed(1)} ${lerp(0, 68, c).toFixed(1)})`);
      els.preFoxRight.setAttribute("opacity", (1 - smoothstep(0.5, 1, pRightClear)).toFixed(3));
    }

    const pFox = norm(ms, 965, 1625);
    if (pFox <= 0) { els.foxHeadWrap.setAttribute("opacity", "0"); els.chestSeam.setAttribute("opacity", "0"); }
    else if (pFox >= 1) {
      els.foxHeadWrap.setAttribute("opacity", "1");
      els.foxHeadWrap.removeAttribute("transform");
      els.foxSheen.setAttribute("opacity", "0");
      els.chestSeam.setAttribute("opacity", "1");
    } else {
      const rotFox = -13 * Math.exp(-5 * pFox) * Math.cos(7.2 * pFox) * (1 - smoothstep(0.84, 1, pFox));
      els.foxHeadWrap.setAttribute("opacity", smoothstep(0, 0.05, pFox).toFixed(3));
      els.foxHeadWrap.setAttribute("transform", foldAxis(985, 896, -29, Math.max(0.01, popSpring(pFox)), rotFox));
      els.foxSheen.setAttribute("opacity", (Math.sin(norm(ms, 985, 1380) * Math.PI) * 0.26).toFixed(3));
      els.chestSeam.setAttribute("opacity", pFox > 0.55 ? "1" : "0");
    }

    const pRecoil = norm(ms, 965, 1600);
    if (pRecoil > 0 && pRecoil < 1) {
      const kick = springPulse(pRecoil, 1.1, 3.6);
      els.leftWingRecoil.setAttribute("transform", rotAt(767, 955, -2.5 * kick));
      els.upperNoseRecoil.setAttribute("transform", rotAt(1475.6, 453, 1.4 * kick));
      els.rightWingRecoil.setAttribute("transform", rotAt(1475.6, 453, 1.8 * kick));
      const bellyDip = Math.max(0, Math.sin(norm(ms, 965, 1360) * Math.PI)) * 7.5 - Math.sin(norm(ms, 1320, 1600) * Math.PI) * 1.8;
      els.underbelly.setAttribute("transform", `translate(0 ${bellyDip.toFixed(2)})`);
    } else {
      for (const el of [els.leftWingRecoil, els.upperNoseRecoil, els.rightWingRecoil, els.underbelly]) el.removeAttribute("transform");
    }

    for (let i = 0; i < els.letters.length; i++) {
      const g = els.letters[i];
      const lp = norm(ms, 1295 + letterDelay[i], 1765 + letterDelay[i]);
      if (lp <= 0) { g.setAttribute("opacity", "0"); g.setAttribute("transform", "translate(0 135)"); }
      else if (lp >= 1) { g.setAttribute("opacity", "1"); g.removeAttribute("transform"); }
      else {
        g.setAttribute("opacity", smoothstep(0, 0.28, lp).toFixed(3));
        g.setAttribute("transform", `translate(0 ${lerp(135, 0, easeOutBack(lp, 0.72)).toFixed(2)})`);
      }
    }

    els.loader?.classList.toggle("visible", ms >= 1940);
  }

  let currentMs = 0;
  let lastTs = null;
  let closedSent = false;

  function closeSplash() {
    if (closedSent) return;
    closedSent = true;
    window.__TAURI__?.core?.invoke?.("close_splashscreen")?.catch?.(() => {});
  }

  window.addEventListener("keydown", (e) => { if ((e.key === "Escape" || e.key === " ") && currentMs >= 1200) closeSplash(); });
  window.addEventListener("click", () => { if (currentMs >= 1200) closeSplash(); });

  function tick(ts) {
    if (lastTs === null) lastTs = ts;
    currentMs += Math.min(50, ts - lastTs);
    lastTs = ts;
    if (currentMs >= DURATION) {
      currentMs = DURATION;
      renderAt(DURATION);
      setTimeout(closeSplash, 200);
      return;
    }
    renderAt(currentMs);
    requestAnimationFrame(tick);
  }

  if (window.matchMedia?.("(prefers-reduced-motion: reduce)")?.matches) {
    currentMs = DURATION;
    renderAt(DURATION);
    setTimeout(closeSplash, 200);
  } else {
    renderAt(0);
    requestAnimationFrame(() => requestAnimationFrame(tick));
  }
})();
