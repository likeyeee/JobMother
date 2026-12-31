export const PLATFORMS = [
  { id: "boss", name: "BOSS 直聘", short: "BOSS", icon: "assets/platforms/boss.png", jobsUrl: "https://www.zhipin.com/web/geek/jobs", supportsSchedule: true, greetingMax: 1000 },
  { id: "zhaopin", name: "智联招聘", short: "智联", icon: "assets/platforms/zhaopin.png", jobsUrl: "https://www.zhaopin.com/jobs/?pageMode=search", supportsSchedule: true, greetingMax: 500 },
  { id: "liepin", name: "猎聘", short: "猎聘", icon: "assets/platforms/liepin.png", jobsUrl: "https://www.liepin.com/zhaopin/", supportsSchedule: false, greetingMax: 1000 },
  { id: "job51", name: "前程无忧", short: "51job", icon: "assets/platforms/job51.png", jobsUrl: "https://we.51job.com/pc/search?searchType=2", supportsSchedule: true, greetingMax: 1000 },
  { id: "job58", name: "58同城", short: "58", icon: "assets/platforms/job58.png", jobsUrl: "https://bj.58.com/job/", supportsSchedule: true, greetingMax: 500 },
  { id: "yupao", name: "鱼泡网", short: "鱼泡", icon: "assets/platforms/yupao.png", jobsUrl: "https://www.yupao.com/zhaogong/", supportsSchedule: true, greetingMax: 300 },
];

export const PLATFORM_MAP = Object.fromEntries(PLATFORMS.map((p) => [p.id, p]));
export const CITY_REQUIRED_PLATFORMS = new Set(["zhaopin", "job51", "job58"]);
export const SCHEDULE_PLATFORMS = PLATFORMS.filter((p) => p.supportsSchedule);

export const DEFAULT_SYSTEM_PROMPT = "你是一名专业、真诚、表达克制的求职助手，不编造简历中不存在的经历。";

export const AI_PRESETS = [
  { id: "deepseek", label: "DeepSeek", provider: "deepseek", baseUrl: "https://api.deepseek.com/v1", defaultModel: "deepseek-chat", envHint: "DEEPSEEK_API_KEY" },
  { id: "opencode", label: "OpenCode Go", provider: "opencode", baseUrl: "https://opencode.ai/zen/go/v1", defaultModel: "deepseek-v3", envHint: "OPENCODE_API_KEY" },
  { id: "openai", label: "OpenAI", provider: "openai", baseUrl: "https://api.openai.com/v1", defaultModel: "gpt-4o-mini", envHint: "OPENAI_API_KEY" },
  { id: "ollama", label: "Ollama 本地", provider: "ollama", baseUrl: "http://127.0.0.1:11434/v1", defaultModel: "qwen2.5:7b", envHint: "" },
];

const STATUS_LABELS = {
  resume_analyze: "分析简历",
  greeting_preview: "预览招呼",
  starting: "准备中",
  running: "运行中",
  paused: "已暂停",
  stopped: "已停止",
  stopping: "正在停止",
  completed: "已完成",
  needs_attention: "需要处理",
  failed: "运行失败",
  interrupted: "已中断",
  waiting: "等待时间段",
  resting: "固定休息中",
  skipped: "已跳过",
  off: "未开启",
  sent: "已送达",
  contacted: "已建立沟通",
  resume_sent: "简历已投递",
  partial: "部分完成",
  unknown: "待核对",
  sending: "发送中",
  not_sent: "未发送",
  draft: "草稿",
  generated: "已生成",
  generating: "正在生成",
  preview: "预览",
  send: "投递",
  login: "登录",
  diagnose: "诊断",
  verify: "核对",
  reply_read: "读取会话",
  reply_generate: "生成回复",
  reply_send: "发送回复",
  reply_auto: "自动回复",
  reply_scan: "扫描待回复",
};

const PLATFORM_STATUS_OVERRIDES = {
  job51: { sent: "简历已投递", contacted: "此前已投递" },
  job58: { sent: "简历已投递", contacted: "此前已投递" },
  zhaopin: { sent: "简历已投递", contacted: "此前已投递" },
  yupao: { sent: "招呼已送达", contacted: "已建立沟通" },
  boss: { sent: "招呼已送达" },
  liepin: { sent: "招呼已送达" },
};

export function statusLabel(value, platform) {
  return PLATFORM_STATUS_OVERRIDES[platform]?.[value] || STATUS_LABELS[value] || value || "-";
}

export function statusTone(value) {
  if (["sent", "resume_sent", "contacted", "completed", "ok", "generated", "ready"].includes(value)) return "ok";
  if (["unknown", "partial", "sending", "paused", "needs_attention", "resting", "waiting", "generating"].includes(value)) return "warn";
  if (["failed", "not_sent", "interrupted", "error"].includes(value)) return "danger";
  if (["running", "starting", "stopping", "send", "preview"].includes(value)) return "accent";
  return "muted";
}

export const THEME_NAMES = { light: "浅色", dark: "深色", system: "跟随系统" };

export const BOSS_SIZES = ["0-20", "20-99", "100-499", "500-999", "1000-9999", "10000以上"];

export const BOSS_CHOICES = {
  薪资待遇: ["", "不限", "3K以下", "3-5K", "5-10K", "10-20K", "20-50K", "50K以上"],
  工作经验: ["", "不限", "在校生", "应届生", "经验不限", "1年以内", "1-3年", "3-5年", "5-10年", "10年以上"],
  学历要求: ["", "不限", "初中及以下", "中专/中技", "高中", "大专", "本科", "硕士", "博士"],
};

export const ZHAOPIN_CHOICES = {
  求职类型: ["不限", "全职", "兼职/临时", "实习", "校园"],
  薪资待遇: ["", "不限", "4K以下", "4K-6K", "6K-8K", "8K-10K", "10K-15K", "15K-25K", "25K-35K", "35K-50K", "50K以上"],
  工作经验: ["", "不限", "经验不限", "1年以下", "1-3年", "3-5年", "5-10年", "10年以上"],
  学历要求: ["", "不限", "初中及以下", "高中", "中专/中技", "大专", "本科", "硕士", "MBA/EMBA", "博士"],
  公司规模: ["不限", "20人以下", "20-99人", "100-299人", "300-499人", "500-999人", "1000-9999人", "10000人以上"],
};

export const LIEPIN_CHOICES = {
  薪资待遇: ["10万以下", "10-15万", "16-20万", "21-30万", "31-50万", "51-100万", "100万以上"],
  工作经验: ["应届生", "实习生", "1年以内", "1-3年", "3-5年", "5-10年", "10年以上"],
  学历要求: ["初中及以下", "高中", "中专/中技", "大专", "本科", "硕士", "博士"],
  公司规模: ["1-49人", "50-99人", "100-499人", "500-999人", "1000-2000人", "2000-5000人", "5000-10000人", "10000人以上"],
  职位来源: ["企业职位", "猎头职位"],
  融资阶段: ["天使轮", "A轮", "B轮", "C轮", "D轮及以上", "已上市", "战略融资", "融资未公开", "其他"],
  公司性质: ["外商独资·外企办事处", "中外合营(合资·合作)", "私营·民营企业", "国有企业", "国内上市公司", "政府机关/非盈利机构", "事业单位", "其他"],
};

export const JOB51_CHOICES = {
  薪资待遇: ["8千以下", "0.8-1万", "1-1.5万", "1.5-2万", "2-3万", "3-4万", "4-5万", "5万以上"],
  工作经验: ["在校生/应届生", "1-3年", "3-5年", "5-10年", "10年以上", "无需经验"],
  学历要求: ["初中及以下", "高中/中技/中专", "大专", "本科", "硕士", "博士", "无学历要求"],
  公司规模: ["少于50人", "50-150人", "150-500人", "500-1000人", "1000-5000人", "5000-10000人", "10000人以上"],
  公司性质: ["国企", "外资（欧美）", "外资（非欧美）", "已上市", "合资", "民营", "外企代表处", "政府机关", "事业单位", "非营利组织", "创业公司"],
};

export const JOB51_CATEGORIES = {
  公司行业: "互联网/IT/电子/通信 > 电子商务",
  职位类型: "运营 > 新媒体运营",
};

export const JOB58_CHOICES = {
  薪资待遇: ["1000元以下", "1000-2000元", "2000-3000元", "3000-5000元", "5000-8000元", "8000-12000元", "12000-20000元", "20000-25000元", "25000元以上"],
  学历要求: ["高中", "技校", "中专", "大专", "本科", "硕士", "博士"],
  工作经验: ["1年以下", "1-2年", "3-5年", "6-7年", "8-10年", "10年以上"],
  福利待遇: ["五险一金", "五险", "包住", "包吃", "年底双薪", "周末双休", "交通补助", "加班补助", "饭补", "话补", "房补"],
  发布时间: ["一天以内", "三天以内", "七天以内", "十五天以内", "一个月以内"],
};

export const YUPAO_CHOICES = {
  薪资待遇: ["3千以下", "3千-5千", "5千-1万", "1万-2万", "2万-3万", "3万-4万", "4万-5万", "5万以上"],
  结算方式: ["日结", "周结", "月结", "完工结算"],
};

export function esc(value) {
  return String(value ?? "")
    .replace(/&/g, "&amp;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/"/g, "&quot;")
    .replace(/'/g, "&#39;");
}

export function formatTime(value, full = false) {
  if (!value) return "-";
  const d = typeof value === "number" ? new Date(value < 1e12 ? value * 1000 : value) : new Date(value);
  if (Number.isNaN(d.getTime())) return String(value);
  return d.toLocaleString("zh-CN", full
    ? { hour12: false }
    : { month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false });
}

export function renderTemplatePreview(template, sample = {}) {
  const vars = {
    title: sample.title || "高级前端工程师",
    company: sample.company || "示例科技",
    city: sample.city || "上海",
    recruiter: sample.recruiter || "HR",
  };
  return String(template || "").replace(/\{(title|company|city|recruiter)\}/g, (_, k) => vars[k]);
}

export function parseLeadingZeroSafeInt(raw, fallback = 0) {
  const cleaned = String(raw ?? "").replace(/^0+(?=\d)/, "").trim();
  if (cleaned === "") return fallback;
  const n = Number(cleaned);
  return Number.isFinite(n) ? Math.max(0, Math.floor(n)) : fallback;
}

export function normalizeModelNames(list) {
  const out = [];
  for (const m of list || []) {
    const name = typeof m === "string" ? m.trim() : String(m?.id || m?.name || "").trim();
    if (name && !out.includes(name)) out.push(name);
  }
  return out;
}

export function renderAccountOptions(accounts, selectedId, emptyLabel = "全部账号") {
  return `<option value="">${esc(emptyLabel)}</option>`
    + accounts.map((a) => `<option value="${esc(a.id)}" ${selectedId === a.id ? "selected" : ""}>${esc(a.alias)}</option>`).join("");
}
