#!/usr/bin/env node
/**
 * Local CLI for viewing, triaging, and promoting anonymous OpenUU issue reports.
 *
 * Supports two transport modes automatically:
 *   1. HTTP Admin API mode: if `ISSUE_REPORT_ADMIN_TOKEN` or `OPS_STATS_TOKEN` is set
 *      (in environment or repo `.env.local`), queries `https://openuu.1kb.ren/v1/issue-report/admin`.
 *   2. Direct Wrangler D1 mode (fallback or `--d1` / `--local`): executes parameterized SQL
 *      against `chameye-coord-db` via `deploy/cloudflare-worker/node_modules/.bin/wrangler`.
 *
 * Usage:
 *   ./scripts/manage-issue-reports.mjs list [--status open|reviewed|promoted|spam|all] [--limit 30]
 *   ./scripts/manage-issue-reports.mjs show <OIR-YYYYMMDD-XXXXXXXX>
 *   ./scripts/manage-issue-reports.mjs mark <OIR-...> <open|reviewed|promoted|archived|spam> [--note "..."]
 *   ./scripts/manage-issue-reports.mjs promote <OIR-...> [--issue <number>] [--dry-run]
 *   ./scripts/manage-issue-reports.mjs delete <OIR-...>
 */

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = dirname(fileURLToPath(import.meta.url));
const ROOT_DIR = resolve(__dirname, "..");
const WORKER_DIR = join(ROOT_DIR, "deploy", "cloudflare-worker");
const WRANGLER_BIN = join(WORKER_DIR, "node_modules", ".bin", "wrangler");
const D1_DB_NAME = process.env.OPENUU_D1_DB || "chameye-coord-db";
const DEFAULT_API_BASE = (process.env.OPENUU_REPORT_API_BASE || "https://openuu.1kb.ren").replace(/\/+$/, "");
const GH_REPO = process.env.OPENUU_GH_REPO || "onekb/OpenUU";

const VALID_STATUSES = new Set(["open", "reviewed", "promoted", "archived", "spam"]);
const REPORT_ID_RE = /^OIR-\d{8}-[0-9A-F]{8}$/i;

function loadDotEnvToken() {
  if (process.env.ISSUE_REPORT_ADMIN_TOKEN) return process.env.ISSUE_REPORT_ADMIN_TOKEN.trim();
  if (process.env.OPS_STATS_TOKEN) return process.env.OPS_STATS_TOKEN.trim();
  const envFile = join(ROOT_DIR, ".env.local");
  if (!existsSync(envFile)) return "";
  const lines = readFileSync(envFile, "utf8").split(/\r?\n/);
  const map = {};
  for (const line of lines) {
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;
    const eq = trimmed.indexOf("=");
    if (eq <= 0) continue;
    const key = trimmed.slice(0, eq).trim();
    let val = trimmed.slice(eq + 1).trim();
    if ((val.startsWith('"') && val.endsWith('"')) || (val.startsWith("'") && val.endsWith("'"))) {
      val = val.slice(1, -1);
    }
    map[key] = val;
  }
  return (map.ISSUE_REPORT_ADMIN_TOKEN || map.OPS_STATS_TOKEN || "").trim();
}

function sqlLiteral(val) {
  if (val === null || val === undefined) return "NULL";
  if (typeof val === "number") {
    if (!Number.isFinite(val)) throw new Error("Invalid numeric SQL value");
    return String(Math.trunc(val));
  }
  return `'${String(val).replace(/'/g, "''")}'`;
}

function runWranglerD1(sql, useLocal = false) {
  if (!existsSync(WRANGLER_BIN)) {
    throw new Error(`Wrangler binary not found at ${WRANGLER_BIN}. Run 'cd deploy/cloudflare-worker && npm install'.`);
  }
  const args = [
    "d1",
    "execute",
    D1_DB_NAME,
    useLocal ? "--local" : "--remote",
    "--json",
    "--command",
    sql,
  ];
  const raw = execFileSync(WRANGLER_BIN, args, {
    cwd: WORKER_DIR,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  const parsed = JSON.parse(raw);
  const first = Array.isArray(parsed) ? parsed[0] : parsed;
  return first?.results || [];
}

async function apiRequest(method, path, token, bodyObj = null) {
  const headers = {
    Authorization: `Bearer ${token}`,
    Accept: "application/json",
  };
  const init = { method, headers };
  if (bodyObj !== null) {
    headers["Content-Type"] = "application/json";
    init.body = JSON.stringify(bodyObj);
  }
  const resp = await fetch(`${DEFAULT_API_BASE}${path}`, init);
  const data = await resp.json().catch(() => ({}));
  if (!resp.ok || !data.ok) {
    throw new Error(`API ${method} ${path} failed (${resp.status}): ${data.error || JSON.stringify(data)}`);
  }
  return data;
}

function parseFlags(args) {
  const positional = [];
  const flags = {};
  for (let i = 0; i < args.length; i++) {
    const a = args[i];
    if (a === "--d1" || a === "--local" || a === "--dry-run" || a === "--json") {
      flags[a.slice(2)] = true;
    } else if (a.startsWith("--") && i + 1 < args.length) {
      flags[a.slice(2)] = args[++i];
    } else {
      positional.push(a);
    }
  }
  return { positional, flags };
}

function formatTime(ms) {
  if (!ms) return "-";
  return new Date(Number(ms)).toISOString().replace("T", " ").slice(0, 19) + "Z";
}

async function listReports(transport, flags) {
  const status = (flags.status || "open").toLowerCase();
  const limit = Math.min(200, Math.max(1, Number(flags.limit || 30) || 30));

  let reports = [];
  let counts = {};

  if (transport.mode === "api") {
    const q = new URLSearchParams({ status, limit: String(limit) });
    if (flags.category) q.set("category", flags.category);
    const data = await apiRequest("GET", `/v1/issue-report/admin?${q}`, transport.token);
    reports = data.reports || [];
    counts = data.counts || {};
  } else {
    try {
      const countRows = runWranglerD1(
        "SELECT status, COUNT(*) AS cnt FROM anonymous_issue_reports GROUP BY status;",
        transport.local
      );
      for (const r of countRows) counts[r.status] = Number(r.cnt || 0);

      const where =
        status !== "all" && VALID_STATUSES.has(status) ? `WHERE status = ${sqlLiteral(status)}` : "";
      reports = runWranglerD1(
        `SELECT report_id, status, report_type, related_issue_number, category, title,
                client_version, host_version, client_os, host_os, github_issue_url, created_at_ms
         FROM anonymous_issue_reports ${where}
         ORDER BY created_at_ms DESC LIMIT ${sqlLiteral(limit)};`,
        transport.local
      );
    } catch (err) {
      const combinedErr = `${err?.message || ""}\n${err?.stdout || ""}\n${err?.stderr || ""}`;
      if (combinedErr.includes("no such table: anonymous_issue_reports")) {
        reports = [];
      } else {
        throw new Error(combinedErr.trim());
      }
    }
  }

  if (flags.json) {
    console.log(JSON.stringify({ counts, reports }, null, 2));
    return;
  }

  console.log(`Transport: ${transport.label} | Status filter: ${status}`);
  console.log(`Counts by status: ${Object.keys(counts).length ? JSON.stringify(counts) : "(no reports yet)"}\n`);

  if (reports.length === 0) {
    console.log("No matching reports found.");
    return;
  }

  for (const r of reports) {
    const ref = r.related_issue_number ? ` (ref #${r.related_issue_number})` : "";
    const ver = [r.client_version, r.host_version].filter(Boolean).join(" -> ") || "ver:n/a";
    const gh = r.github_issue_url ? ` -> ${r.github_issue_url}` : "";
    console.log(
      `[${r.report_id}] [${r.status}] (${r.report_type}/${r.category}${ref}) ${formatTime(r.created_at_ms)} | ${ver}${gh}`
    );
    console.log(`  ${r.title}`);
  }
}

async function getReport(transport, rawId) {
  if (!rawId || !REPORT_ID_RE.test(rawId)) {
    throw new Error(`Invalid report ID '${rawId || ""}' (expected OIR-YYYYMMDD-XXXXXXXX).`);
  }
  const id = rawId.toUpperCase();
  if (transport.mode === "api") {
    const data = await apiRequest("GET", `/v1/issue-report/admin/${id}`, transport.token);
    return data.report;
  }
  const rows = runWranglerD1(
    `SELECT * FROM anonymous_issue_reports WHERE report_id = ${sqlLiteral(id)} LIMIT 1;`,
    transport.local
  );
  if (!rows.length) {
    throw new Error(`Report not found: ${id}`);
  }
  return rows[0];
}

async function updateReport(transport, id, patch) {
  if (transport.mode === "api") {
    await apiRequest("PATCH", `/v1/issue-report/admin/${id}`, transport.token, patch);
    return;
  }
  const sets = [`updated_at_ms = ${sqlLiteral(Date.now())}`];
  if (patch.status !== undefined) sets.push(`status = ${sqlLiteral(patch.status)}`);
  if (patch.github_issue_url !== undefined) sets.push(`github_issue_url = ${sqlLiteral(patch.github_issue_url)}`);
  if (patch.admin_note !== undefined) sets.push(`admin_note = ${sqlLiteral(patch.admin_note)}`);
  runWranglerD1(
    `UPDATE anonymous_issue_reports SET ${sets.join(", ")} WHERE report_id = ${sqlLiteral(id)};`,
    transport.local
  );
}

async function showReport(transport, rawId, flags) {
  const r = await getReport(transport, rawId);
  if (flags.json) {
    console.log(JSON.stringify(r, null, 2));
    return;
  }
  console.log("=".repeat(76));
  console.log(`Report ID   : ${r.report_id}`);
  console.log(`Status      : ${r.status}`);
  console.log(`Type / Cat  : ${r.report_type} / ${r.category}`);
  console.log(`Related #   : ${r.related_issue_number || "-"}`);
  console.log(`Created     : ${formatTime(r.created_at_ms)}`);
  console.log(`Versions    : Client=${r.client_version || "-"} | Host=${r.host_version || "-"}`);
  console.log(`Platforms   : Client=${r.client_os || "-"} | Host=${r.host_os || "-"}`);
  console.log(`Mode / Net  : ${r.mode || "-"} / ${r.network_path || "-"}`);
  console.log(`Locale / AI : ${r.user_locale || "-"} / ${r.agent_name || "-"}`);
  if (r.github_issue_url) console.log(`GitHub URL  : ${r.github_issue_url}`);
  if (r.admin_note) console.log(`Admin Note  : ${r.admin_note}`);
  console.log(`Title       : ${r.title}`);
  console.log("-".repeat(76));
  console.log(r.markdown_body);
  console.log("=".repeat(76));
}

async function promoteReport(transport, rawId, flags) {
  const r = await getReport(transport, rawId);
  const targetIssue = flags.issue ? Number(flags.issue) : r.related_issue_number ? Number(r.related_issue_number) : null;
  const headerBanner = `> *Submitted anonymously via OpenUU Issue Assistant (Receipt: \`${r.report_id}\`)*\n\n`;
  const fullBody = `${headerBanner}${r.markdown_body}\n`;

  if (flags["dry-run"]) {
    console.log(`[DRY-RUN] Would publish ${r.report_id} to ${GH_REPO}:`);
    if (targetIssue && r.report_type === "comment") {
      console.log(`  Action : gh issue comment ${targetIssue} --repo ${GH_REPO}`);
    } else if (targetIssue && flags.issue) {
      console.log(`  Action : gh issue comment ${targetIssue} --repo ${GH_REPO}`);
    } else {
      console.log(`  Action : gh issue create --repo ${GH_REPO} --title ${JSON.stringify(r.title)}`);
    }
    console.log("-".repeat(60));
    console.log(fullBody);
    return;
  }

  const tmpDir = mkdtempSync(join(tmpdir(), "openuu-report-"));
  const bodyFile = join(tmpDir, "body.md");
  writeFileSync(bodyFile, fullBody, "utf8");

  let ghUrl = "";
  try {
    const asComment = Boolean(flags.issue) || (r.report_type === "comment" && targetIssue);
    if (asComment && targetIssue) {
      ghUrl = execFileSync(
        "gh",
        ["issue", "comment", String(targetIssue), "--repo", GH_REPO, "--body-file", bodyFile],
        { encoding: "utf8" }
      ).trim();
    } else {
      ghUrl = execFileSync(
        "gh",
        ["issue", "create", "--repo", GH_REPO, "--title", r.title, "--body-file", bodyFile],
        { encoding: "utf8" }
      ).trim();
    }
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }

  await updateReport(transport, r.report_id, {
    status: "promoted",
    github_issue_url: ghUrl,
  });

  console.log(`Promoted ${r.report_id} -> ${ghUrl}`);
}

function printUsage() {
  console.log(`Usage:
  ./scripts/manage-issue-reports.mjs list [--status open|reviewed|promoted|spam|all] [--limit 30] [--d1] [--local]
  ./scripts/manage-issue-reports.mjs show <OIR-YYYYMMDD-XXXXXXXX> [--json]
  ./scripts/manage-issue-reports.mjs mark <OIR-...> <open|reviewed|promoted|archived|spam> [--note "..."]
  ./scripts/manage-issue-reports.mjs promote <OIR-...> [--issue <number>] [--dry-run]
  ./scripts/manage-issue-reports.mjs delete <OIR-...>`);
}

async function main() {
  const { positional, flags } = parseFlags(process.argv.slice(2));
  const cmd = (positional[0] || "list").toLowerCase();
  if (cmd === "help" || cmd === "-h" || cmd === "--help") {
    printUsage();
    return;
  }

  const token = flags.d1 || flags.local ? "" : loadDotEnvToken();
  const transport = token
    ? { mode: "api", token, local: false, label: `HTTP API (${DEFAULT_API_BASE})` }
    : {
        mode: "d1",
        token: "",
        local: Boolean(flags.local),
        label: `Wrangler D1 (${D1_DB_NAME}, ${flags.local ? "--local" : "--remote"})`,
      };

  if (cmd === "list") {
    await listReports(transport, flags);
  } else if (cmd === "show" || cmd === "get") {
    await showReport(transport, positional[1], flags);
  } else if (cmd === "mark") {
    const id = (positional[1] || "").toUpperCase();
    const st = (positional[2] || "").toLowerCase();
    if (!REPORT_ID_RE.test(id) || !VALID_STATUSES.has(st)) {
      throw new Error("Usage: mark <OIR-...> <open|reviewed|promoted|archived|spam> [--note '...']");
    }
    await updateReport(transport, id, {
      status: st,
      ...(flags.note !== undefined ? { admin_note: flags.note } : {}),
    });
    console.log(`Updated ${id} -> status=${st}`);
  } else if (cmd === "promote") {
    await promoteReport(transport, positional[1], flags);
  } else if (cmd === "delete") {
    const id = (positional[1] || "").toUpperCase();
    if (!REPORT_ID_RE.test(id)) {
      throw new Error("Usage: delete <OIR-...>");
    }
    if (transport.mode === "api") {
      await apiRequest("DELETE", `/v1/issue-report/admin/${id}`, transport.token);
    } else {
      runWranglerD1(
        `DELETE FROM anonymous_issue_reports WHERE report_id = ${sqlLiteral(id)};`,
        transport.local
      );
    }
    console.log(`Deleted ${id}`);
  } else {
    printUsage();
    process.exitCode = 1;
  }
}

main().catch((err) => {
  console.error(`ERROR: ${err?.message || err}`);
  process.exitCode = 1;
});
