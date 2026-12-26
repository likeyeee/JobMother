import assert from "node:assert/strict";
import test from "node:test";

import {
  MAX_PROFILE_ITEMS,
  addBulletItem,
  appendSkills,
  buildResumeDraft,
  classifyDropPaths,
  fileExtBadge,
  hasDraggedFiles,
  isDuplicateDrop,
  isHtml5FileDragAllowed,
  isResumeDraftDirty,
  makeDropStamp,
  pickSupportedResumePath,
  removeListItem,
  serializeProfileForBackend,
  shouldShowRawEditor,
  tokenizeSkills,
  updateBulletItem,
  validateResumeSavePayload,
} from "../modules/resume_core.js";
import { renderGlobalPresetPage } from "../modules/strategy.js";

test("drag-drop path classifier accepts PDF/DOCX/MD/TXT, rejects unsupported types, and honors lock", () => {
  assert.deepEqual(
    classifyDropPaths(["C:\\Users\\demo\\陈嘉树_AI应用开发.PDF"]),
    { mode: "valid", path: "C:\\Users\\demo\\陈嘉树_AI应用开发.PDF", baseName: "陈嘉树_AI应用开发.PDF" },
  );
  assert.deepEqual(
    classifyDropPaths(["/tmp/readme.png", "/tmp/resume.md"]),
    { mode: "valid", path: "/tmp/resume.md", baseName: "resume.md" },
  );
  assert.deepEqual(
    classifyDropPaths(["C:\\docs\\old_resume.doc"]),
    { mode: "invalid", path: "C:\\docs\\old_resume.doc", baseName: "old_resume.doc" },
  );
  assert.deepEqual(
    classifyDropPaths(["C:\\docs\\valid.pdf"], { locked: true }),
    { mode: "locked", path: "", baseName: "" },
  );
  assert.equal(pickSupportedResumePath(["a.png", "b.docx"]), "b.docx");
  assert.deepEqual(fileExtBadge("陈嘉树.pdf"), { label: "PDF", tone: "pdf" });
  assert.deepEqual(fileExtBadge("cv.md"), { label: "MD", tone: "md" });
});

test("dual-channel native drag-drop deduplicates identical drops within 350ms window", () => {
  const paths = ["C:\\Users\\demo\\cv.pdf"];
  const stamp = makeDropStamp(paths, 10_000);
  assert.equal(isDuplicateDrop(stamp, paths, 10_000), true);
  assert.equal(isDuplicateDrop(stamp, paths, 10_350), true);
  assert.equal(isDuplicateDrop(stamp, paths, 10_351), false);
  assert.equal(isDuplicateDrop(stamp, ["C:\\Users\\demo\\other.pdf"], 10_050), false);
});

test("skill tokenizer and appendSkills deduplicate across CN/EN separators and enforce 30-item cap", () => {
  assert.deepEqual(tokenizeSkills("Rust、TypeScript, Python；RAG\nLLM Agent，Rust"), [
    "Rust",
    "TypeScript",
    "Python",
    "RAG",
    "LLM Agent",
    "Rust",
  ]);

  const first = appendSkills(["Rust"], "Rust、Tokio, Tauri; React");
  assert.deepEqual(first.items, ["Rust", "Tokio", "Tauri", "React"]);
  assert.equal(first.addedCount, 3);
  assert.equal(first.capped, false);

  const many = Array.from({ length: 40 }, (_, i) => `Skill_${i}`).join("、");
  const capped = appendSkills([], many);
  assert.equal(capped.items.length, MAX_PROFILE_ITEMS);
  assert.equal(capped.capped, true);
});

test("bullet CRUD preserves immutability and drops blank entries cleanly", () => {
  const base = ["主导 Agent 编排系统"];
  const added = addBulletItem(base, "  优化延迟降低 45% ");
  assert.deepEqual(base, ["主导 Agent 编排系统"]);
  assert.deepEqual(added.items, ["主导 Agent 编排系统", "优化延迟降低 45%"]);

  const edited = updateBulletItem(added.items, 1, "端到端延迟降低 52%");
  assert.deepEqual(edited, ["主导 Agent 编排系统", "端到端延迟降低 52%"]);

  const emptied = updateBulletItem(edited, 1, "   ");
  assert.deepEqual(emptied, ["主导 Agent 编排系统"]);
  assert.deepEqual(removeListItem(emptied, 0), []);
});

test("resume draft dirty tracking and unified saveAll validation enforce backend invariants", () => {
  const doc = {
    source_name: "陈嘉树_AI应用开发.pdf",
    text: "陈嘉树，4年全栈与 AI 应用开发经验。",
    revision: "rev-abc",
    profile: {
      summary: "4年全栈与 AI 应用开发经验",
      skills: ["Rust", "TypeScript"],
      experiences: ["主导企业级 Agent 平台"],
      strengths: ["高并发系统落地"],
    },
  };

  const draft = buildResumeDraft(doc);
  assert.equal(isResumeDraftDirty(draft, doc), false);
  assert.equal(shouldShowRawEditor(doc, false), false);
  assert.equal(shouldShowRawEditor(doc, true), true);
  assert.equal(shouldShowRawEditor(null, false), true);

  // Edit only a skill -> dirty, produces atomic saveAll with profile only (preserves raw text)
  draft.profile.skills.push("RAG");
  assert.equal(isResumeDraftDirty(draft, doc), true);
  const res = validateResumeSavePayload(draft, doc);
  assert.equal(res.ok, true);
  assert.equal(res.payload.action, "saveAll");
  assert.equal("text" in res.payload, false);
  assert.deepEqual(res.payload.profile.skills, ["Rust", "TypeScript", "RAG"]);

  // Empty summary rejected cleanly before IPC
  draft.profile.summary = "   ";
  const bad = validateResumeSavePayload(draft, doc);
  assert.equal(bad.ok, false);
  assert.match(bad.error, /个人概况/);

  // Serialization strips whitespace & duplicates
  const serialized = serializeProfileForBackend({
    summary: "  AI Engineer  ",
    skills: ["Rust", " Rust ", "", "Tokio"],
    experiences: ["  Built X  ", ""],
    strengths: ["Fast"],
  });
  assert.deepEqual(serialized, {
    summary: "AI Engineer",
    skills: ["Rust", "Tokio"],
    experiences: ["Built X"],
    strengths: ["Fast"],
  });
});

test("rendered Default Resume view eliminates redundant save buttons, folds raw text by default, and renders structured persona", () => {
  const doc = {
    source_name: "陈嘉树_AI应用开发.pdf",
    text: "陈嘉树简历全文示例内容",
    revision: "rev-1",
    profile_model: "deepseek-chat",
    profile: {
      summary: "AI 应用与 Rust 桌面端工程师",
      skills: ["Rust", "Tauri", "LLM"],
      experiences: ["主导多账号投递引擎重构"],
      strengths: ["全栈工程效率极高"],
    },
  };
  const baseStore = {
    globalPreset: { platform: "boss", search: { keywords: [], city: "北京", filters: {} }, run: {}, message: {}, match: {} },
    globalPresetDraft: { platform: "boss", search: { keywords: [], city: "北京", filters: {} }, run: {}, message: {}, match: {} },
    globalResume: { document: doc, state: { status: "ready", note: "" } },
    resumeDrafts: { global: buildResumeDraft(doc), account: null },
    resumeUi: { global: { rawExpanded: false, analyzing: false }, account: { rawExpanded: false, analyzing: false } },
    presetSubTab: "resume",
    presetAccordions: { platform: false, advanced: false },
    paceCustomMode: { global: false, account: false },
    regions: { provinces: [] },
    presetSaveFlash: "",
  };

  const html = renderGlobalPresetPage(baseStore);
  assert.ok(html.includes("保存全局模板"), "single unified save button must exist");
  assert.ok(!html.includes("保存正文"), "redundant 保存正文 button must be removed");
  assert.ok(!html.includes("保存 4 项画像"), "redundant 保存 4 项画像 button must be removed");
  assert.ok(!html.includes("data-strat-resume-text"), "raw text editor must be collapsed by default when doc exists");
  assert.ok(html.includes("resume-banner"), "compact attached resume banner must render");
  assert.ok(html.includes("persona-summary-editor"), "inline summary card must render");
  assert.ok(html.includes("skill-chip"), "skill tag pills must render");
  assert.ok(html.includes("pb-editor"), "structured bullet editors must render");
  assert.ok(!html.includes("data-strat-profile"), "legacy 4-textarea grid must be completely removed");

  // Expanding raw text renders clean raw drawer
  baseStore.resumeUi.global.rawExpanded = true;
  assert.ok(renderGlobalPresetPage(baseStore).includes("data-strat-resume-text"));

  // Analyzing state renders skeleton loading
  baseStore.resumeUi.global.analyzing = true;
  assert.ok(renderGlobalPresetPage(baseStore).includes("persona-skeleton"));
});

test("HTML5 file drag predicate accepts Windows PDF/MD/DOCX MIME variants and ignores text selection drags", () => {
  // Plain text selection drags must NEVER be hijacked
  assert.equal(hasDraggedFiles({ types: ["text/plain"], items: [{ kind: "string", type: "text/plain" }], files: [] }), false);
  assert.equal(isHtml5FileDragAllowed({ types: ["text/plain"], items: [{ kind: "string", type: "text/plain" }], files: [] }), false);

  // Chromium hides filenames during dragenter/dragover; Windows MIME variants for PDF/MD/DOCX must allow +Copy
  for (const mime of ["application/pdf", "application/x-pdf", "application/octet-stream", "", "text/markdown", "text/plain"]) {
    assert.equal(
      isHtml5FileDragAllowed({ types: ["Files"], items: [{ kind: "file", type: mime }], files: [] }),
      true,
      `MIME "${mime}" must be allowed during dragover`,
    );
  }
  // Obvious media files rejected on hover
  assert.equal(
    isHtml5FileDragAllowed({ types: ["Files"], items: [{ kind: "file", type: "image/png" }], files: [] }),
    false,
  );
  // Real File objects on drop strictly enforce extensions
  assert.equal(isHtml5FileDragAllowed({ files: [{ name: "陈嘉树_AI应用开发.pdf" }] }), true);
  assert.equal(isHtml5FileDragAllowed({ files: [{ name: "photo.jpg" }] }), false);
});
