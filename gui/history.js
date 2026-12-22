// ScanForge output-history store (v0.5.0) — shared verbatim by the
// desktop GUI (gui/) and the web app (web/); keep the two copies
// identical (gui/check-ui.mjs asserts this and unit-tests the logic).
//
// A history entry is one execution: {id, task, fileName, startedAt,
// status, durationMs, log:[{text, kind}]}. Persisted history stores
// text log + metadata only — never thumbnails or file contents.
// Entries are untrusted text (file names, engine messages): they are
// schema-validated and size-capped on load, and the frontends render
// them with textContent only.
//
// Caps (Wade accepted a cap, 2026-12-21): at most MAX_ENTRIES runs
// and a caller-chosen serialized-size budget (desktop 8 MiB in app
// data; web 2 MiB in localStorage, safely under the ~5 MiB browser
// quota). Oldest runs are pruned first. A save that still fails
// (quota) prunes half the remaining history and retries once; it
// never throws into the UI.
"use strict";

const ScanForgeHistory = (() => {
  const MAX_ENTRIES = 500;
  const MAX_LOG_LINES = 200;
  const MAX_LOG_CHARS = 20000;
  const MAX_NAME_CHARS = 512;
  const TASKS = new Set(["convert", "views"]);
  const STATUSES = new Set(["running", "done", "failed"]);
  const KINDS = new Set(["", "ok", "fail"]);

  function capText(value, max) {
    return typeof value === "string" ? value.slice(0, max) : "";
  }

  // Validate one raw entry; returns a clean entry or null. A run
  // still marked "running" at load time was interrupted by the app
  // closing, so it is recorded as failed.
  function sanitizeEntry(raw) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const id = capText(raw.id, 64);
    if (!id || !TASKS.has(raw.task)) return null;
    const startedAt = Number(raw.startedAt);
    if (!Number.isFinite(startedAt) || startedAt <= 0) return null;
    let status = STATUSES.has(raw.status) ? raw.status : "failed";
    if (status === "running") status = "failed";
    const durationMs = Number(raw.durationMs);
    const log = [];
    let logChars = 0;
    if (Array.isArray(raw.log)) {
      for (const line of raw.log.slice(0, MAX_LOG_LINES)) {
        if (!line || typeof line !== "object") continue;
        const text = capText(line.text, MAX_LOG_CHARS);
        if (!text || logChars + text.length > MAX_LOG_CHARS) continue;
        logChars += text.length;
        log.push({ text, kind: KINDS.has(line.kind) ? line.kind : "" });
      }
    }
    return {
      id,
      task: raw.task,
      fileName: capText(raw.fileName, MAX_NAME_CHARS) || "(unnamed)",
      startedAt,
      status,
      durationMs:
        Number.isFinite(durationMs) && durationMs >= 0
          ? Math.min(durationMs, 24 * 60 * 60 * 1000)
          : null,
      log,
    };
  }

  function entryBytes(entry) {
    return JSON.stringify(entry).length;
  }

  // Newest first; enforce entry-count and size budgets, oldest
  // pruned first. The newest entry is always kept.
  function pruneEntries(entries, budgetBytes) {
    const sorted = [...entries].sort((a, b) => b.startedAt - a.startedAt);
    const kept = [];
    let bytes = 2; // "[]"
    for (const entry of sorted) {
      if (kept.length >= MAX_ENTRIES) break;
      const size = entryBytes(entry) + 1;
      if (kept.length > 0 && bytes + size > budgetBytes) break;
      kept.push(entry);
      bytes += size;
    }
    return kept;
  }

  function serializeHistory(entries, budgetBytes) {
    return JSON.stringify(pruneEntries(entries, budgetBytes));
  }

  // Parse persisted history; corrupt or schema-invalid data yields
  // an empty history, never an exception.
  function parseHistory(text, budgetBytes) {
    if (typeof text !== "string" || text.length > budgetBytes * 2) return [];
    let parsed;
    try {
      parsed = JSON.parse(text);
    } catch {
      return [];
    }
    if (!Array.isArray(parsed)) return [];
    const seen = new Set();
    const entries = [];
    for (const raw of parsed) {
      const entry = sanitizeEntry(raw);
      if (entry && !seen.has(entry.id)) {
        seen.add(entry.id);
        entries.push(entry);
      }
    }
    return pruneEntries(entries, budgetBytes);
  }

  function formatDuration(durationMs) {
    if (durationMs === null || durationMs === undefined) return "";
    if (durationMs < 1000) return `${Math.round(durationMs)} ms`;
    if (durationMs < 60000) return `${(durationMs / 1000).toFixed(1)}s`;
    const minutes = Math.floor(durationMs / 60000);
    const seconds = Math.round((durationMs % 60000) / 1000);
    return `${minutes}m ${seconds}s`;
  }

  // Async store over a caller-provided backend:
  //   load(): Promise<string|null>, save(text), clear()
  // save/clear may throw (quota); persist() prunes and retries once.
  function createHistoryStore({ load, save, clear, budgetBytes }) {
    let entries = [];
    return {
      async init() {
        try {
          entries = parseHistory(await load(), budgetBytes);
        } catch {
          entries = [];
        }
        return this.list();
      },
      list() {
        return [...entries];
      },
      async upsert(entry) {
        const clean = sanitizeEntry(entry);
        if (!clean) return this.list();
        // A live run keeps its true status in memory; only the
        // persisted copy is subject to interrupted-run relabeling.
        if (entry.status === "running") clean.status = "running";
        entries = pruneEntries(
          [clean, ...entries.filter((e) => e.id !== clean.id)],
          budgetBytes
        );
        await this.persist();
        return this.list();
      },
      async persist() {
        try {
          await save(serializeHistory(entries, budgetBytes));
        } catch {
          // Quota or IO failure: drop the oldest half, retry once,
          // then give up quietly — history must never break a run.
          entries = entries.slice(0, Math.ceil(entries.length / 2));
          try {
            await save(serializeHistory(entries, budgetBytes));
          } catch {
            /* keep in-memory history only */
          }
        }
      },
      async clear() {
        entries = [];
        try {
          await clear();
        } catch {
          try {
            await save("[]");
          } catch {
            /* in-memory clear already done */
          }
        }
        return this.list();
      },
    };
  }

  return {
    MAX_ENTRIES,
    MAX_LOG_LINES,
    MAX_LOG_CHARS,
    sanitizeEntry,
    parseHistory,
    pruneEntries,
    serializeHistory,
    formatDuration,
    createHistoryStore,
  };
})();

if (typeof globalThis !== "undefined") {
  globalThis.ScanForgeHistory = ScanForgeHistory;
  // Cache compatibility: a browser holding the pre-rename history.js
  // (PlyForgeHistory) or app.js must never break the UI (v1.0.0 help
  // buttons died exactly that way). Publish both names.
  globalThis.PlyForgeHistory = ScanForgeHistory;
}
