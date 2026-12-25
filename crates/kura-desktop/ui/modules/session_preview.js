/**
 * Pure headless session payload preview parser (ZERO DOM dependencies).
 */

const FORMAT_LABELS = Object.freeze({
  empty: "等待粘贴",
  curl: "Copy as cURL",
  json: "Cookie JSON",
  storage_state: "Playwright storageState",
  cookie_header: "Cookie 请求头",
  unknown: "未识别格式",
});

const COOKIE_NAME_RE = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

const makeResult = (format, cookieCount = 0, hasUserAgent = false) =>
  Object.freeze({ format, formatLabel: FORMAT_LABELS[format], cookieCount, hasUserAgent, valid: cookieCount > 0 });

function collectCookieNames(raw, targetSet) {
  const cleaned = String(raw || "")
    .replace(/^cookie:\s*/i, "")
    .replace(/^\^?["']|\^?["']$/g, "")
    .trim();
  for (const part of cleaned.split(";")) {
    const eq = part.indexOf("=");
    if (eq <= 0) continue;
    const name = part.slice(0, eq).trim();
    if (COOKIE_NAME_RE.test(name)) targetSet.add(name);
  }
}

function parseCurlPreview(text) {
  const normalized = /\^\r?\n|\^"/.test(text)
    ? text.replace(/\^\r?\n/g, " ").replace(/\^(["%&|<>^])/g, "$1")
    : text;
  const names = new Set();
  let hasUserAgent = false;
  let m;

  const bRe = /(?:^|\s)(?:-b|--cookie)\s+(?:'([^']*)'|"([^"]*)"|(\S+))/gi;
  while ((m = bRe.exec(normalized)) !== null) collectCookieNames(m[1] ?? m[2] ?? m[3], names);

  const hRe = /(?:^|\s)(?:-H|--header)\s+(?:'([^']*)'|"([^"]*)")/gi;
  while ((m = hRe.exec(normalized)) !== null) {
    const hdr = m[1] ?? m[2] ?? "";
    if (/^cookie\s*:/i.test(hdr)) collectCookieNames(hdr, names);
    if (/^user-agent\s*:/i.test(hdr)) hasUserAgent = true;
  }
  return { cookieCount: names.size, hasUserAgent };
}

const countJsonCookies = (arr) =>
  arr.filter((item) => item && typeof item === "object" && typeof item.name === "string" && item.name.trim().length > 0 && item.value != null).length;

export function inspectSessionPayload(rawText) {
  const text = String(rawText ?? "").trim();
  if (!text) return makeResult("empty");

  if (/^\s*curl\b/i.test(text)) {
    const { cookieCount, hasUserAgent } = parseCurlPreview(text);
    return makeResult("curl", cookieCount, hasUserAgent);
  }

  if (text.startsWith("[") || text.startsWith("{")) {
    try {
      const parsed = JSON.parse(text);
      if (Array.isArray(parsed)) return makeResult("json", countJsonCookies(parsed));
      if (parsed && typeof parsed === "object" && Array.isArray(parsed.cookies)) {
        return makeResult("storage_state", countJsonCookies(parsed.cookies));
      }
    } catch {
      return makeResult("unknown");
    }
  }

  if (/^cookie\s*:/i.test(text) || /^[^\s;=]+=[^\r\n]*(?:;\s*[^\s;=]+=[^\r\n]*)*$/i.test(text)) {
    const names = new Set();
    collectCookieNames(text, names);
    if (names.size > 0) return makeResult("cookie_header", names.size);
  }

  return makeResult("unknown");
}
