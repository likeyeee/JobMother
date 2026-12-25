export const PACE_TIERS = [
  { id: "calm", label: "从容", range: "15-25s", action_delay: [1.5, 3.5], job_delay: [15, 25], cooldown_seconds: [60, 120], cooldown_every: 5 },
  { id: "balanced", label: "均衡", range: "10-18s", action_delay: [1, 2], job_delay: [10, 18], cooldown_seconds: [45, 90], cooldown_every: 5 },
  { id: "fast", label: "流畅", range: "8-16s", action_delay: [0.6, 1.4], job_delay: [8, 16], cooldown_seconds: [30, 60], cooldown_every: 5 },
];

const TIER_MAP = Object.fromEntries(PACE_TIERS.map((t) => [t.id, t]));

const pairEq = (pair, a, b) =>
  Array.isArray(pair) && pair.length >= 2
  && Math.abs(Number(pair[0]) - a) < 1e-6
  && Math.abs(Number(pair[1]) - b) < 1e-6;

export function paceTierPreset(tierId) {
  const tier = TIER_MAP[tierId] || TIER_MAP.balanced;
  return {
    action_delay: [...tier.action_delay],
    job_delay: [...tier.job_delay],
    cooldown_seconds: [...tier.cooldown_seconds],
    cooldown_every: 5,
  };
}

export function currentPaceTier(run) {
  if (!run || typeof run !== "object") return "balanced";
  if (Number(run.cooldown_every ?? 5) !== 5) return "custom";
  const { job_delay: jd, cooldown_seconds: cd } = run;
  if ((pairEq(jd, 15, 25) || pairEq(jd, 15, 30)) && pairEq(cd, 60, 120)) return "calm";
  if ((pairEq(jd, 10, 18) || pairEq(jd, 12, 22)) && (pairEq(cd, 45, 90) || pairEq(cd, 40, 80))) return "balanced";
  if (pairEq(jd, 8, 16) && pairEq(cd, 30, 60)) return "fast";
  return "custom";
}
