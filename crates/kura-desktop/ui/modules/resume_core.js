export const RESUME_EXT_RE = /\.(pdf|docx|md|txt)$/i;
export const RESUME_ACCEPT_ATTR = ".pdf,.docx,.md,.txt";
export const MAX_RESUME_FILE_BYTES = 10 * 1024 * 1024;
export const MAX_PROFILE_ITEMS = 30;
export const MAX_PROFILE_ITEM_CHARS = 2000;
export const MAX_SUMMARY_CHARS = 4000;

export const fileBaseName = (p) => String(p || "").split(/[\\/]/).pop() || "简历";

export function fileExtBadge(sourceName) {
  const m = String(sourceName || "").match(/\.([a-z0-9]+)$/i);
  const ext = (m ? m[1] : "").toLowerCase();
  if (ext === "pdf") return { label: "PDF", tone: "pdf" };
  if (ext === "docx") return { label: "DOCX", tone: "docx" };
  if (ext === "md") return { label: "MD", tone: "md" };
  if (ext === "txt") return { label: "TXT", tone: "txt" };
  return { label: "TEXT", tone: "txt" };
}

export function pickSupportedResumePath(paths) {
  return (Array.isArray(paths) ? paths.find((p) => RESUME_EXT_RE.test(String(p || ""))) : "") || "";
}

export function classifyDropPaths(paths, { locked = false } = {}) {
  if (locked) return { mode: "locked", path: "", baseName: "" };
  const list = Array.isArray(paths) ? paths.map((p) => String(p || "")).filter(Boolean) : [];
  if (!list.length) return { mode: "valid", path: "", baseName: "" };
  const supported = pickSupportedResumePath(list);
  return supported
    ? { mode: "valid", path: supported, baseName: fileBaseName(supported) }
    : { mode: "invalid", path: list[0], baseName: fileBaseName(list[0]) };
}

export function isDuplicateDrop(lastDrop, paths, now = Date.now(), windowMs = 350) {
  if (!lastDrop || !lastDrop.key) return false;
  const key = (Array.isArray(paths) ? paths : []).map((p) => String(p || "")).join("\0");
  return key !== "" && key === lastDrop.key && now - lastDrop.at >= 0 && now - lastDrop.at <= windowMs;
}

export function makeDropStamp(paths, now = Date.now()) {
  return { key: (Array.isArray(paths) ? paths : []).map((p) => String(p || "")).join("\0"), at: now };
}

export function tokenizeSkills(raw) {
  return String(raw || "")
    .split(/[\r\n,，、;；]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

function cleanUniqueList(items) {
  const seen = new Set();
  const out = [];
  for (const raw of Array.isArray(items) ? items : []) {
    const val = String(raw || "").trim();
    if (!val || seen.has(val)) continue;
    seen.add(val);
    out.push(val);
    if (out.length >= MAX_PROFILE_ITEMS) break;
  }
  return out;
}

function suggestionFields(raw) {
  const fields = {};
  for (const key of ["target_roles", "match_terms"]) {
    const terms = cleanUniqueList(Array.isArray(raw?.[key]) ? raw[key] : []);
    if (terms.length) fields[key] = terms;
  }
  return fields;
}

// Recommendations are a draft until the user picks a direction and saves it.
// Never turn resume sentences into implicit searches or broaden to other roles.
export function resumeDirections(doc) {
  const fold = s => String(s || "").normalize("NFKC").replace(/[\s\u200b-\u200d\ufeff]/g, "").toLowerCase();
  const source = fold(doc?.text);
  if (!source || !doc?.profile) return [];
  const valid = s => /^[\p{L}\p{N} #+.\-]{2,20}$/u.test(s) &&
    (s.match(/\d/g) || []).length <= 2 && !/姓名|手机|微信|公司|邮箱|地址|电话|先生|女士|指令/.test(s) &&
    source.includes(fold(s));
  const fields = suggestionFields(doc.profile);
  const terms = (fields.match_terms || []).filter(valid).slice(0, 8);
  return (fields.target_roles || []).filter(valid).slice(0, 3).map(role => {
    // A short role name already present in the title is useful on boards
    // whose search box treats a longer phrase as an exact string.
    const suffix = role.match(/(?:带货主播|直播主持人|产品经理|平面设计师|交互设计师|前端开发|后端开发|测试工程师|数据分析师|销售顾问|运营专员|会计助理)$/u)?.[0];
    const keywords = [...new Set([role, suffix].filter(Boolean))];
    return { role, keywords, terms: [...new Set([...keywords, ...terms])] };
  });
}

export function normalizeProfileDraft(raw) {
  if (!raw || typeof raw !== "object") {
    return { summary: "", skills: [], experiences: [], strengths: [] };
  }
  const toList = (v) => (Array.isArray(v) ? v : String(v || "").split(/\r?\n/));
  return {
    summary: String(raw.summary || ""),
    skills: cleanUniqueList(toList(raw.skills)),
    experiences: cleanUniqueList(toList(raw.experiences)),
    strengths: cleanUniqueList(toList(raw.strengths)),
    ...suggestionFields(raw),
  };
}

export function appendSkills(existing, rawInput) {
  const base = cleanUniqueList(existing);
  const seen = new Set(base);
  let addedCount = 0;
  let capped = false;
  for (const token of tokenizeSkills(rawInput)) {
    if (seen.has(token)) continue;
    if (base.length >= MAX_PROFILE_ITEMS) { capped = true; break; }
    seen.add(token);
    base.push(token);
    addedCount++;
  }
  return { items: base, addedCount, capped };
}

export function addBulletItem(list, rawValue) {
  const base = Array.isArray(list) ? [...list] : [];
  const val = String(rawValue || "").trim();
  if (!val) return { items: base, added: false, capped: false };
  if (base.length >= MAX_PROFILE_ITEMS) return { items: base, added: false, capped: true };
  if (base.includes(val)) return { items: base, added: false, capped: false };
  base.push(val);
  return { items: base, added: true, capped: false };
}

export function updateBulletItem(list, index, rawValue) {
  const base = Array.isArray(list) ? [...list] : [];
  if (!Number.isInteger(index) || index < 0 || index >= base.length) return base;
  const val = String(rawValue || "").trim();
  if (!val) {
    base.splice(index, 1);
    return base;
  }
  base[index] = val;
  return base;
}

export function removeListItem(list, index) {
  const base = Array.isArray(list) ? [...list] : [];
  if (!Number.isInteger(index) || index < 0 || index >= base.length) return base;
  base.splice(index, 1);
  return base;
}

export function buildResumeDraft(doc) {
  const hasProfile = !!(doc && doc.profile && typeof doc.profile === "object");
  return {
    revision: doc?.revision || "",
    text: doc?.text || "",
    hasProfile,
    profile: hasProfile ? normalizeProfileDraft(doc.profile) : null,
  };
}

export function isResumeDraftDirty(draft, doc) {
  if (!draft) return false;
  const baseText = doc?.text || "";
  if (draft.text !== baseText) return true;
  const baseHas = !!(doc && doc.profile && typeof doc.profile === "object");
  if (!baseHas && !draft.profile) return false;
  if (baseHas !== !!draft.profile) return true;
  const normA = serializeProfileForBackend(draft.profile);
  const normB = serializeProfileForBackend(normalizeProfileDraft(doc.profile));
  return JSON.stringify(normA) !== JSON.stringify(normB);
}

export function serializeProfileForBackend(profile) {
  if (!profile) return null;
  return {
    summary: String(profile.summary || "").trim(),
    skills: cleanUniqueList(profile.skills),
    experiences: cleanUniqueList(profile.experiences),
    strengths: cleanUniqueList(profile.strengths),
    ...suggestionFields(profile),
  };
}

export function validateResumeSavePayload(draft, doc) {
  const textChanged = draft.text !== (doc?.text || "");
  const trimmedText = String(draft.text || "").trim();
  const payload = { action: "saveAll" };
  if (doc?.revision) payload.revision = doc.revision;
  if (textChanged || !doc) {
    if (!trimmedText) return { ok: false, error: "简历正文不能为空，请先拖入文件或粘贴正文" };
    payload.text = draft.text;
  }
  if (draft.profile) {
    const serialized = serializeProfileForBackend(draft.profile);
    const hasAnyField = serialized.summary || serialized.skills.length || serialized.experiences.length || serialized.strengths.length;
    if (hasAnyField) {
      if (!serialized.summary) return { ok: false, error: "请填写个人概况摘要后再保存" };
      if (serialized.summary.length > MAX_SUMMARY_CHARS) return { ok: false, error: "个人概况不能超过 4,000 字" };
      for (const list of [serialized.skills, serialized.experiences, serialized.strengths]) {
        if (list.length > MAX_PROFILE_ITEMS) return { ok: false, error: `每项特点最多 ${MAX_PROFILE_ITEMS} 条` };
        if (list.some((s) => s.length > MAX_PROFILE_ITEM_CHARS)) {
          return { ok: false, error: `单条内容不能超过 ${MAX_PROFILE_ITEM_CHARS} 字` };
        }
      }
      const previous = doc?.profile && serializeProfileForBackend(normalizeProfileDraft(doc.profile));
      if (!textChanged || JSON.stringify(serialized) !== JSON.stringify(previous)) {
        if (textChanged) {
          delete serialized.target_roles;
          delete serialized.match_terms;
        }
        payload.profile = serialized;
      }
    }
  }
  return { ok: true, payload };
}

export function shouldShowRawEditor(doc, expanded) {
  return !doc || !!expanded;
}

const NON_DOCUMENT_MIME_RE = /^(image|video|audio|font)\//i;

export function hasDraggedFiles(dt) {
  if (!dt) return false;
  if (dt.files && dt.files.length > 0) return true;
  if (dt.items && dt.items.length > 0) {
    for (const item of dt.items) {
      if (item?.kind === "file") return true;
    }
  }
  if (dt.types && dt.types.length > 0) {
    for (const t of dt.types) {
      if (t === "Files" || t === "application/x-moz-file") return true;
    }
  }
  return false;
}

export function isHtml5FileDragAllowed(dt) {
  if (!hasDraggedFiles(dt)) return false;
  const files = [...(dt?.files || [])];
  if (files.length > 0) {
    return files.some((f) => RESUME_EXT_RE.test(f?.name || ""));
  }
  const fileItems = [...(dt?.items || [])].filter((it) => it?.kind === "file");
  if (!fileItems.length) return true;
  // During dragenter/dragover Chromium hides filenames and Windows may map PDF/MD to
  // application/x-pdf, application/octet-stream, or empty MIME; reject only obvious media types.
  return fileItems.some((it) => {
    const t = String(it.type || "").trim();
    return !t || !NON_DOCUMENT_MIME_RE.test(t);
  });
}
