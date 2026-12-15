/**
 * OpenUU Anonymous Issue Collector (Cloudflare Workers + D1)
 *
 * Routes (path-only on `openuu.1kb.ren/v1/issue-report*` so origin routes stay untouched):
 *   - GET    /v1/issue-report                 -> Minimal bilingual web submission page (supports `#...` prefill)
 *   - POST   /v1/issue-report                 -> Public anonymous report submission (rate-limited, auto-redacted)
 *   - GET    /v1/issue-report/admin           -> Admin list reports (Bearer ISSUE_REPORT_ADMIN_TOKEN or OPS_STATS_TOKEN)
 *   - GET    /v1/issue-report/admin/:id       -> Admin get full report
 *   - PATCH  /v1/issue-report/admin/:id       -> Admin update status / github_issue_url / admin_note (POST also accepted)
 *   - DELETE /v1/issue-report/admin/:id       -> Admin delete report
 */

const MAX_REPORT_REQUEST_BYTES = 49152; // 48 KiB bounded stream read
const MAX_MARKDOWN_BODY_CHARS = 24000;
const MAX_TITLE_CHARS = 200;
const MAX_SHORT_FIELD_CHARS = 160;

const REPORT_RL_WINDOW_MS = 15 * 60 * 1000; // 15 minutes
const REPORT_RL_LOCKOUT_MS = 15 * 60 * 1000; // 15 minutes
const REPORT_RL_MAX_SUBMISSIONS = 6; // Max 6 submissions per 15m per hashed IP

const VALID_REPORT_TYPES = new Set(["bug", "feature", "comment"]);
const VALID_CATEGORIES = new Set([
  "connection",
  "black_screen",
  "quality_perf",
  "input_clipboard",
  "mouse_touch_snug",
  "install_av_crash",
  "self_host",
  "feature_request",
]);
const VALID_MODES = new Set(["single_window", "full_desktop", "n/a"]);
const VALID_NETWORK_PATHS = new Set([
  "lan",
  "p2p",
  "relay",
  "vpn",
  "self_hosted",
  "unknown",
]);
const VALID_STATUSES = new Set(["open", "reviewed", "promoted", "archived", "spam"]);

let issueReportSchemaReady = false;

export async function ensureIssueReportSchema(db) {
  if (issueReportSchemaReady) return;
  await db.batch([
    db.prepare(`
      CREATE TABLE IF NOT EXISTS anonymous_issue_reports (
        report_id TEXT PRIMARY KEY,
        status TEXT NOT NULL DEFAULT 'open',
        report_type TEXT NOT NULL,
        related_issue_number INTEGER,
        category TEXT NOT NULL,
        title TEXT NOT NULL,
        user_locale TEXT NOT NULL DEFAULT '',
        client_version TEXT NOT NULL DEFAULT '',
        host_version TEXT NOT NULL DEFAULT '',
        client_os TEXT NOT NULL DEFAULT '',
        host_os TEXT NOT NULL DEFAULT '',
        mode TEXT NOT NULL DEFAULT 'n/a',
        network_path TEXT NOT NULL DEFAULT 'unknown',
        agent_name TEXT NOT NULL DEFAULT '',
        markdown_body TEXT NOT NULL,
        ip_hash TEXT NOT NULL,
        github_issue_url TEXT NOT NULL DEFAULT '',
        admin_note TEXT NOT NULL DEFAULT '',
        created_at_ms INTEGER NOT NULL,
        updated_at_ms INTEGER NOT NULL
      )
    `),
    db.prepare(`
      CREATE INDEX IF NOT EXISTS idx_air_status_created
      ON anonymous_issue_reports(status, created_at_ms DESC)
    `),
    db.prepare(`
      CREATE INDEX IF NOT EXISTS idx_air_created
      ON anonymous_issue_reports(created_at_ms DESC)
    `),
    db.prepare(`
      CREATE TABLE IF NOT EXISTS rate_limits (
        ip_hash TEXT PRIMARY KEY,
        fail_count INTEGER NOT NULL,
        window_start_ms INTEGER NOT NULL,
        locked_until_ms INTEGER NOT NULL
      )
    `),
  ]);
  issueReportSchemaReady = true;
}

async function runWithIssueReportSchema(db, fn) {
  try {
    return await fn();
  } catch (err) {
    if (/no such table/i.test(String(err?.message || err))) {
      issueReportSchemaReady = false;
      await ensureIssueReportSchema(db);
      return await fn();
    }
    throw err;
  }
}

export function issueReportCorsHeaders(extra = {}) {
  return {
    "access-control-allow-origin": "*",
    "access-control-allow-methods": "GET, POST, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers": "content-type, authorization",
    ...extra,
  };
}

function reportJsonResponse(body, status = 200, extraHeaders = {}) {
  return new Response(JSON.stringify(body), {
    status,
    headers: issueReportCorsHeaders({
      "content-type": "application/json; charset=utf-8",
      "cache-control": "no-store",
      ...extraHeaders,
    }),
  });
}

function bytesToHex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/**
 * Constant-time secret comparison using SHA-256 digests so neither content nor secret length leaks.
 */
async function constantTimeTokenEquals(expected, provided) {
  if (typeof expected !== "string" || typeof provided !== "string") return false;
  if (expected.length === 0 || provided.length === 0) return false;
  const enc = new TextEncoder();
  const [dExpected, dProvided] = await Promise.all([
    crypto.subtle.digest("SHA-256", enc.encode(expected)),
    crypto.subtle.digest("SHA-256", enc.encode(provided)),
  ]);
  let equalDigest = false;
  if (typeof crypto.subtle.timingSafeEqual === "function") {
    equalDigest = crypto.subtle.timingSafeEqual(dExpected, dProvided);
  } else {
    const a = new Uint8Array(dExpected);
    const b = new Uint8Array(dProvided);
    let diff = a.byteLength ^ b.byteLength;
    const len = Math.min(a.byteLength, b.byteLength);
    for (let i = 0; i < len; i++) {
      diff |= a[i] ^ b[i];
    }
    equalDigest = diff === 0;
  }
  return equalDigest && expected.length === provided.length;
}

async function hashReportClientIp(request) {
  const ip =
    request.headers.get("CF-Connecting-IP") ||
    request.headers.get("X-Forwarded-For") ||
    "unknown";
  const data = new TextEncoder().encode(`openuu-issue-report-rl-v1:${ip}`);
  const digest = await crypto.subtle.digest("SHA-256", data);
  return bytesToHex(new Uint8Array(digest));
}

export function generateReportId(nowMs = Date.now()) {
  const d = new Date(nowMs);
  const yyyy = String(d.getUTCFullYear());
  const mm = String(d.getUTCMonth() + 1).padStart(2, "0");
  const dd = String(d.getUTCDate()).padStart(2, "0");
  const rand = new Uint8Array(4);
  crypto.getRandomValues(rand);
  const suffix = bytesToHex(rand).toUpperCase();
  return `OIR-${yyyy}${mm}${dd}-${suffix}`;
}

/**
 * Defense-in-depth server-side redaction for accidental secrets left in reports.
 */
export function sanitizeSensitiveText(input) {
  if (typeof input !== "string" || input.length === 0) return "";
  let out = input;
  // 1. openuu:// connection tickets / URLs
  out = out.replace(/openuu:\/\/[^\s"'<>)\]`]+/gi, "openuu://<REDACTED>");
  // 2. Authorization Bearer tokens
  out = out.replace(/\bBearer\s+[A-Za-z0-9._~+/=-]{12,}/gi, "Bearer <REDACTED>");
  // 3. Labeled 9-digit device codes (e.g. "device code: 123 456 789", "设备码：123-456-789")
  out = out.replace(
    /((?:device[\s_-]*code|设备码|设备代码|配对码)\s*[:：=]\s*)\d{3}[\s-]?\d{3}[\s-]?\d{3}\b/gi,
    "$1<REDACTED>"
  );
  // 4. Labeled PIN / access passwords (e.g. "访问密码: 123456", "PIN: 889900")
  out = out.replace(
    /((?:access[\s_-]*password|pairing[\s_-]*pin|\bpin\b|访问密码|连接密码)\s*[:：=]\s*)[^\s,;，；\n]{4,32}/gi,
    "$1<REDACTED>"
  );
  return out;
}

function cleanSingleLine(val, maxLen = MAX_SHORT_FIELD_CHARS) {
  if (typeof val !== "string") return "";
  return sanitizeSensitiveText(val.replace(/[\r\n\t]+/g, " ").trim()).slice(0, maxLen);
}

/**
 * Stream-read request body with hard byte cap to avoid unbounded memory buffering.
 */
async function readBoundedJsonBody(request, maxBytes = MAX_REPORT_REQUEST_BYTES) {
  const declaredLen = Number(request.headers.get("content-length") || 0);
  if (declaredLen > maxBytes) {
    return { ok: false, status: 413, error: "payload_too_large" };
  }
  if (!request.body) {
    return { ok: false, status: 400, error: "empty_body" };
  }
  const reader = request.body.getReader();
  const chunks = [];
  let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > maxBytes) {
        try {
          await reader.cancel();
        } catch {
          // ignore cancel errors
        }
        return { ok: false, status: 413, error: "payload_too_large" };
      }
      chunks.push(value);
    }
  } finally {
    try {
      reader.releaseLock();
    } catch {
      // ignore
    }
  }

  if (total === 0) {
    return { ok: false, status: 400, error: "empty_body" };
  }

  const merged = new Uint8Array(total);
  let offset = 0;
  for (const c of chunks) {
    merged.set(c, offset);
    offset += c.byteLength;
  }

  try {
    const text = new TextDecoder("utf-8", { fatal: false }).decode(merged);
    return { ok: true, data: JSON.parse(text) };
  } catch {
    return { ok: false, status: 400, error: "invalid_json" };
  }
}

async function checkAndConsumeReportQuota(db, ipHash, now) {
  const rlKey = `issue-report:${ipHash}`;
  const row = await db
    .prepare("SELECT fail_count, window_start_ms, locked_until_ms FROM rate_limits WHERE ip_hash = ?")
    .bind(rlKey)
    .first();

  if (row && Number(row.locked_until_ms) > now) {
    return { allowed: false, retryAfterSec: Math.ceil((Number(row.locked_until_ms) - now) / 1000) };
  }

  let count = 1;
  let winStart = now;
  if (row && now - Number(row.window_start_ms) <= REPORT_RL_WINDOW_MS) {
    count = Number(row.fail_count) + 1;
    winStart = Number(row.window_start_ms);
  }

  const lockedUntil = count > REPORT_RL_MAX_SUBMISSIONS ? now + REPORT_RL_LOCKOUT_MS : 0;

  await db
    .prepare(`
      INSERT INTO rate_limits (ip_hash, fail_count, window_start_ms, locked_until_ms)
      VALUES (?, ?, ?, ?)
      ON CONFLICT(ip_hash) DO UPDATE SET
        fail_count = excluded.fail_count,
        window_start_ms = excluded.window_start_ms,
        locked_until_ms = excluded.locked_until_ms
    `)
    .bind(rlKey, count, winStart, lockedUntil)
    .run();

  if (lockedUntil > now) {
    return { allowed: false, retryAfterSec: Math.ceil(REPORT_RL_LOCKOUT_MS / 1000) };
  }
  return { allowed: true, retryAfterSec: 0 };
}

export function validateAndNormalizeReportPayload(raw) {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) {
    return { ok: false, error: "invalid_payload_object" };
  }

  // Optional honeypot field for bots scraping the web form
  if (typeof raw.website_url === "string" && raw.website_url.trim().length > 0) {
    return { ok: false, error: "spam_detected" };
  }

  const rawType = String(raw.report_type || "bug").trim().toLowerCase();
  const reportType = VALID_REPORT_TYPES.has(rawType) ? rawType : "bug";

  let relatedIssueNumber = null;
  if (raw.related_issue_number !== null && raw.related_issue_number !== undefined && raw.related_issue_number !== "") {
    const parsedNum = Number(raw.related_issue_number);
    if (!Number.isInteger(parsedNum) || parsedNum <= 0 || parsedNum > 1_000_000) {
      return { ok: false, error: "invalid_related_issue_number" };
    }
    relatedIssueNumber = parsedNum;
  }

  const rawCat = String(raw.category || (reportType === "feature" ? "feature_request" : "connection"))
    .trim()
    .toLowerCase();
  const category = VALID_CATEGORIES.has(rawCat)
    ? rawCat
    : reportType === "feature"
      ? "feature_request"
      : "connection";

  const title = cleanSingleLine(raw.title, MAX_TITLE_CHARS);
  if (title.length < 4) {
    return { ok: false, error: "title_too_short", message: "Title must be at least 4 characters." };
  }

  const rawBody = typeof raw.markdown_body === "string" ? raw.markdown_body.trim() : "";
  if (rawBody.length < 20) {
    return {
      ok: false,
      error: "markdown_body_too_short",
      message: "markdown_body must be at least 20 characters.",
    };
  }
  if (rawBody.length > MAX_MARKDOWN_BODY_CHARS) {
    return {
      ok: false,
      error: "markdown_body_too_long",
      message: `markdown_body exceeds ${MAX_MARKDOWN_BODY_CHARS} characters.`,
    };
  }
  const markdownBody = sanitizeSensitiveText(rawBody);

  const rawMode = String(raw.mode || "n/a").trim().toLowerCase();
  const mode = VALID_MODES.has(rawMode) ? rawMode : "n/a";

  const rawNet = String(raw.network_path || "unknown").trim().toLowerCase();
  const networkPath = VALID_NETWORK_PATHS.has(rawNet) ? rawNet : "unknown";

  return {
    ok: true,
    record: {
      report_type: reportType,
      related_issue_number: relatedIssueNumber,
      category,
      title,
      user_locale: cleanSingleLine(raw.user_locale, 32),
      client_version: cleanSingleLine(raw.client_version, 64),
      host_version: cleanSingleLine(raw.host_version, 64),
      client_os: cleanSingleLine(raw.client_os, MAX_SHORT_FIELD_CHARS),
      host_os: cleanSingleLine(raw.host_os, MAX_SHORT_FIELD_CHARS),
      mode,
      network_path: networkPath,
      agent_name: cleanSingleLine(raw.agent_name, 80),
      markdown_body: markdownBody,
    },
  };
}

async function handleSubmitIssueReport(request, env) {
  if (!env?.DB) {
    return reportJsonResponse({ ok: false, error: "db_unavailable" }, 503);
  }

  const parsed = await readBoundedJsonBody(request);
  if (!parsed.ok) {
    return reportJsonResponse({ ok: false, error: parsed.error }, parsed.status);
  }

  const validated = validateAndNormalizeReportPayload(parsed.data);
  if (!validated.ok) {
    return reportJsonResponse(
      { ok: false, error: validated.error, message: validated.message || validated.error },
      400
    );
  }

  const now = Date.now();
  const ipHash = await hashReportClientIp(request);
  const quota = await runWithIssueReportSchema(env.DB, () =>
    checkAndConsumeReportQuota(env.DB, ipHash, now)
  );
  if (!quota.allowed) {
    return reportJsonResponse(
      {
        ok: false,
        error: "rate_limited",
        retry_after_sec: quota.retryAfterSec,
        message: "Too many submissions from this network. Please wait 15 minutes and try again.",
      },
      429,
      { "retry-after": String(quota.retryAfterSec) }
    );
  }

  const reportId = generateReportId(now);
  const rec = validated.record;

  await runWithIssueReportSchema(env.DB, () =>
    env.DB.prepare(`
      INSERT INTO anonymous_issue_reports (
        report_id, status, report_type, related_issue_number, category, title,
        user_locale, client_version, host_version, client_os, host_os,
        mode, network_path, agent_name, markdown_body, ip_hash,
        github_issue_url, admin_note, created_at_ms, updated_at_ms
      ) VALUES (?, 'open', ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, '', '', ?, ?)
    `)
      .bind(
        reportId,
        rec.report_type,
        rec.related_issue_number,
        rec.category,
        rec.title,
        rec.user_locale,
        rec.client_version,
        rec.host_version,
        rec.client_os,
        rec.host_os,
        rec.mode,
        rec.network_path,
        rec.agent_name,
        rec.markdown_body,
        ipHash,
        now,
        now
      )
      .run()
  );

  console.log(
    JSON.stringify({
      event: "issue_report_submitted",
      report_id: reportId,
      report_type: rec.report_type,
      category: rec.category,
      related_issue_number: rec.related_issue_number,
      client_version: rec.client_version,
      host_version: rec.host_version,
    })
  );

  return reportJsonResponse(
    {
      ok: true,
      report_id: reportId,
      created_at_ms: now,
      message: "Anonymous report submitted to the OpenUU team.",
    },
    201
  );
}

async function authenticateReportAdmin(request, env) {
  const expected = String(env?.ISSUE_REPORT_ADMIN_TOKEN || env?.OPS_STATS_TOKEN || "").trim();
  if (!expected) {
    return { ok: false, status: 503, error: "admin_token_not_configured" };
  }
  const authHeader = String(request.headers.get("Authorization") || "");
  const provided = authHeader.startsWith("Bearer ") ? authHeader.slice(7).trim() : "";
  const valid = await constantTimeTokenEquals(expected, provided);
  if (!valid) {
    return { ok: false, status: 401, error: "unauthorized" };
  }
  return { ok: true };
}

async function handleAdminIssueReports(request, reqUrl, subPath, env) {
  const auth = await authenticateReportAdmin(request, env);
  if (!auth.ok) {
    return reportJsonResponse({ ok: false, error: auth.error }, auth.status);
  }
  if (!env?.DB) {
    return reportJsonResponse({ ok: false, error: "db_unavailable" }, 503);
  }

  return runWithIssueReportSchema(env.DB, async () => {
    const reportId = subPath.replace(/^\/+/, "").trim();

  // List reports: GET /v1/issue-report/admin
  if (!reportId) {
    if (request.method !== "GET") {
      return reportJsonResponse({ ok: false, error: "method_not_allowed" }, 405);
    }
    const rawStatus = (reqUrl.searchParams.get("status") || "open").trim().toLowerCase();
    const rawCategory = (reqUrl.searchParams.get("category") || "").trim().toLowerCase();
    const includeBody = reqUrl.searchParams.get("include_body") === "1";
    const limit = Math.min(200, Math.max(1, Number(reqUrl.searchParams.get("limit") || 50) || 50));
    const offset = Math.max(0, Number(reqUrl.searchParams.get("offset") || 0) || 0);

    const conditions = [];
    const binds = [];
    if (rawStatus !== "all" && VALID_STATUSES.has(rawStatus)) {
      conditions.push("status = ?");
      binds.push(rawStatus);
    }
    if (rawCategory && VALID_CATEGORIES.has(rawCategory)) {
      conditions.push("category = ?");
      binds.push(rawCategory);
    }

    const whereSql = conditions.length > 0 ? `WHERE ${conditions.join(" AND ")}` : "";
    const cols = includeBody
      ? `report_id, status, report_type, related_issue_number, category, title,
         user_locale, client_version, host_version, client_os, host_os, mode,
         network_path, agent_name, markdown_body, github_issue_url, admin_note,
         created_at_ms, updated_at_ms`
      : `report_id, status, report_type, related_issue_number, category, title,
         user_locale, client_version, host_version, client_os, host_os, mode,
         network_path, agent_name, LENGTH(markdown_body) AS body_length,
         github_issue_url, admin_note, created_at_ms, updated_at_ms`;

    const [rowsRes, countsRes] = await Promise.all([
      env.DB.prepare(
        `SELECT ${cols} FROM anonymous_issue_reports ${whereSql}
         ORDER BY created_at_ms DESC LIMIT ? OFFSET ?`
      )
        .bind(...binds, limit, offset)
        .all(),
      env.DB.prepare(
        `SELECT status, COUNT(*) AS cnt FROM anonymous_issue_reports GROUP BY status`
      ).all(),
    ]);

    const statusCounts = {};
    for (const c of countsRes?.results || []) {
      statusCounts[String(c.status)] = Number(c.cnt || 0);
    }

    return reportJsonResponse({
      ok: true,
      counts: statusCounts,
      limit,
      offset,
      reports: rowsRes?.results || [],
    });
  }

  // Single report operations: /v1/issue-report/admin/:reportId
  if (!/^OIR-\d{8}-[0-9A-F]{8}$/i.test(reportId)) {
    return reportJsonResponse({ ok: false, error: "invalid_report_id" }, 400);
  }
  const normalizedId = reportId.toUpperCase();

  if (request.method === "GET") {
    const row = await env.DB.prepare(
      `SELECT report_id, status, report_type, related_issue_number, category, title,
              user_locale, client_version, host_version, client_os, host_os, mode,
              network_path, agent_name, markdown_body, github_issue_url, admin_note,
              created_at_ms, updated_at_ms
       FROM anonymous_issue_reports WHERE report_id = ?`
    )
      .bind(normalizedId)
      .first();

    if (!row) {
      return reportJsonResponse({ ok: false, error: "not_found" }, 404);
    }
    return reportJsonResponse({ ok: true, report: row });
  }

  if (request.method === "PATCH" || request.method === "POST") {
    const parsed = await readBoundedJsonBody(request, 8192);
    if (!parsed.ok) {
      return reportJsonResponse({ ok: false, error: parsed.error }, parsed.status);
    }
    const body = parsed.data || {};
    const updates = [];
    const binds = [];

    if (body.status !== undefined) {
      const st = String(body.status).trim().toLowerCase();
      if (!VALID_STATUSES.has(st)) {
        return reportJsonResponse({ ok: false, error: "invalid_status" }, 400);
      }
      updates.push("status = ?");
      binds.push(st);
    }
    if (body.github_issue_url !== undefined) {
      updates.push("github_issue_url = ?");
      binds.push(cleanSingleLine(String(body.github_issue_url), 256));
    }
    if (body.admin_note !== undefined) {
      updates.push("admin_note = ?");
      binds.push(cleanSingleLine(String(body.admin_note), 500));
    }

    if (updates.length === 0) {
      return reportJsonResponse({ ok: false, error: "no_fields_to_update" }, 400);
    }

    const now = Date.now();
    updates.push("updated_at_ms = ?");
    binds.push(now, normalizedId);

    const res = await env.DB.prepare(
      `UPDATE anonymous_issue_reports SET ${updates.join(", ")} WHERE report_id = ?`
    )
      .bind(...binds)
      .run();

    if (!res?.meta?.changes) {
      return reportJsonResponse({ ok: false, error: "not_found" }, 404);
    }
    return reportJsonResponse({ ok: true, report_id: normalizedId, updated_at_ms: now });
  }

  if (request.method === "DELETE") {
    const res = await env.DB.prepare(
      "DELETE FROM anonymous_issue_reports WHERE report_id = ?"
    )
      .bind(normalizedId)
      .run();
    if (!res?.meta?.changes) {
      return reportJsonResponse({ ok: false, error: "not_found" }, 404);
    }
    return reportJsonResponse({ ok: true, deleted: normalizedId });
  }

    return reportJsonResponse({ ok: false, error: "method_not_allowed" }, 405);
  });
}

function renderIssueReportHtml() {
  return `<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1" />
  <meta name="robots" content="noindex" />
  <title>OpenUU — Anonymous Issue Submission / 匿名问题提交</title>
  <style>
    :root {
      color-scheme: light dark;
      --bg: #f8fafc;
      --card: #ffffff;
      --text: #0f172a;
      --muted: #64748b;
      --border: #e2e8f0;
      --accent: #18181b;
      --accent-fg: #ffffff;
      --input-bg: #ffffff;
      --warn-bg: #fffbeb;
      --warn-border: #fde68a;
      --warn-text: #92400e;
      --ok-bg: #f0fdf4;
      --ok-border: #bbf7d0;
      --ok-text: #166534;
      --err-bg: #fef2f2;
      --err-border: #fecaca;
      --err-text: #991b1b;
    }
    @media (prefers-color-scheme: dark) {
      :root {
        --bg: #09090b;
        --card: #18181b;
        --text: #f4f4f5;
        --muted: #a1a1aa;
        --border: #27272a;
        --accent: #f4f4f5;
        --accent-fg: #09090b;
        --input-bg: #121215;
        --warn-bg: #291d09;
        --warn-border: #78350f;
        --warn-text: #fcd34d;
        --ok-bg: #052e16;
        --ok-border: #14532d;
        --ok-text: #86efac;
        --err-bg: #2a0a0a;
        --err-border: #7f1d1d;
        --err-text: #fca5a5;
      }
    }
    * { box-sizing: border-box; }
    body {
      margin: 0;
      font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, "PingFang SC", "Microsoft YaHei", sans-serif;
      background: var(--bg);
      color: var(--text);
      line-height: 1.55;
      padding: 24px 16px 56px;
    }
    .wrap { max-width: 760px; margin: 0 auto; }
    .topbar {
      display: flex;
      justify-content: space-between;
      align-items: center;
      margin-bottom: 16px;
      gap: 12px;
    }
    .brand {
      font-weight: 700;
      font-size: 1.1rem;
      text-decoration: none;
      color: var(--text);
    }
    .lang-btn {
      background: transparent;
      border: 1px solid var(--border);
      color: var(--text);
      border-radius: 8px;
      padding: 6px 12px;
      font-size: 0.85rem;
      cursor: pointer;
    }
    .card {
      background: var(--card);
      border: 1px solid var(--border);
      border-radius: 14px;
      padding: 22px;
      box-shadow: 0 1px 3px rgba(0, 0, 0, 0.04);
    }
    h1 { font-size: 1.3rem; margin: 0 0 6px; }
    .sub { color: var(--muted); font-size: 0.92rem; margin: 0 0 16px; }
    .banner {
      border-radius: 10px;
      padding: 12px 14px;
      font-size: 0.88rem;
      margin-bottom: 18px;
      border: 1px solid var(--warn-border);
      background: var(--warn-bg);
      color: var(--warn-text);
    }
    .banner a { color: inherit; font-weight: 600; }
    .grid {
      display: grid;
      grid-template-columns: 1fr 1fr;
      gap: 12px;
      margin-bottom: 12px;
    }
    @media (max-width: 600px) {
      .grid { grid-template-columns: 1fr; }
    }
    .field { margin-bottom: 12px; }
    label {
      display: block;
      font-size: 0.85rem;
      font-weight: 600;
      margin-bottom: 5px;
    }
    input, select, textarea {
      width: 100%;
      background: var(--input-bg);
      color: var(--text);
      border: 1px solid var(--border);
      border-radius: 8px;
      padding: 9px 11px;
      font-size: 0.92rem;
      font-family: inherit;
    }
    textarea {
      min-height: 230px;
      resize: vertical;
      font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
      font-size: 0.86rem;
    }
    .hp { position: absolute; left: -9999px; opacity: 0; pointer-events: none; }
    .actions {
      display: flex;
      flex-wrap: wrap;
      gap: 10px;
      align-items: center;
      margin-top: 16px;
    }
    .btn-primary {
      background: var(--accent);
      color: var(--accent-fg);
      border: none;
      border-radius: 9px;
      padding: 10px 18px;
      font-size: 0.94rem;
      font-weight: 600;
      cursor: pointer;
    }
    .btn-primary:disabled { opacity: 0.55; cursor: not-allowed; }
    .btn-secondary {
      background: transparent;
      color: var(--text);
      border: 1px solid var(--border);
      border-radius: 9px;
      padding: 9px 14px;
      font-size: 0.88rem;
      cursor: pointer;
    }
    .result {
      display: none;
      margin-top: 16px;
      border-radius: 10px;
      padding: 14px;
      font-size: 0.92rem;
    }
    .result.ok {
      display: block;
      background: var(--ok-bg);
      border: 1px solid var(--ok-border);
      color: var(--ok-text);
    }
    .result.err {
      display: block;
      background: var(--err-bg);
      border: 1px solid var(--err-border);
      color: var(--err-text);
    }
    code {
      font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
      font-weight: 700;
    }
  </style>
</head>
<body>
  <div class="wrap">
    <div class="topbar">
      <a class="brand" href="https://openuu.1kb.ren/">OpenUU</a>
      <button type="button" class="lang-btn" id="langBtn">English / 中文</button>
    </div>

    <div class="card">
      <h1 id="t_title">匿名问题反馈</h1>
      <p class="sub" id="t_sub">无需 GitHub 账号。建议先将官方引导链接发给豆包、ChatGPT、Claude 或 WorkBuddy 协助排查，再将生成的脱敏报告在此一键提交。</p>

      <div class="banner" id="t_banner">
        隐私提醒：提交前请确认正文不包含 <strong>9 位设备码、访问密码、openuu:// 连接串或自建 Token</strong>。你可点击下方「一键隐私脱敏检查」自动掩码。
      </div>

      <form id="reportForm">
        <input class="hp" type="text" name="website_url" id="website_url" tabindex="-1" autocomplete="off" />

        <div class="grid">
          <div>
            <label for="report_type" id="l_type">反馈类型</label>
            <select id="report_type">
              <option value="bug" id="opt_bug">Bug 故障报告</option>
              <option value="comment" id="opt_comment">补充已有 Issue</option>
              <option value="feature" id="opt_feature">功能建议 / 平台适配</option>
            </select>
          </div>
          <div>
            <label for="category" id="l_cat">问题分类</label>
            <select id="category">
              <option value="connection" id="c_conn">1. 连接失败 / 掉线 / 卡同步</option>
              <option value="black_screen" id="c_black">2. 黑屏 / 窗口拉不起 / 锁屏熄屏</option>
              <option value="quality_perf" id="c_perf">3. 画面模糊 / 卡顿延迟 / 功耗高</option>
              <option value="input_clipboard" id="c_input">4. 键盘打字 / 快捷键 / 剪贴板文件</option>
              <option value="mouse_touch_snug" id="c_mouse">5. 鼠标偏移 / 滚轮 / 触控与 Snug</option>
              <option value="install_av_crash" id="c_av">6. 安装失败 / 杀软误报 / 启动闪退</option>
              <option value="self_host" id="c_self">7. 自建节点 / 端口 / 代理兼容</option>
              <option value="feature_request" id="c_feat">8. 功能建议 / 新系统适配</option>
            </select>
          </div>
        </div>

        <div class="field">
          <label for="title" id="l_summary">问题标题 *</label>
          <input type="text" id="title" required maxlength="200" placeholder="[Bug][Windows -> macOS] 简明概括你遇到的问题" />
        </div>

        <div class="grid">
          <div>
            <label for="client_version" id="l_cver">控制端 OpenUU 版本</label>
            <input type="text" id="client_version" maxlength="64" placeholder="v0.11.0" />
          </div>
          <div>
            <label for="host_version" id="l_hver">被控端 OpenUU 版本</label>
            <input type="text" id="host_version" maxlength="64" placeholder="v0.11.0" />
          </div>
        </div>

        <div class="grid">
          <div>
            <label for="client_os" id="l_cos">控制端系统与设备</label>
            <input type="text" id="client_os" maxlength="160" placeholder="Windows 11 / iOS 18 / Chrome..." />
          </div>
          <div>
            <label for="host_os" id="l_hos">被控端系统与缩放比例</label>
            <input type="text" id="host_os" maxlength="160" placeholder="macOS 15.4 arm64 / Win11 225%..." />
          </div>
        </div>

        <div class="grid">
          <div>
            <label for="mode" id="l_mode">远控模式</label>
            <select id="mode">
              <option value="single_window" id="m_single">单应用独立窗口 (Single Window)</option>
              <option value="full_desktop" id="m_full">整屏桌面 (Full Desktop)</option>
              <option value="n/a" id="m_na">不适用 (N/A)</option>
            </select>
          </div>
          <div>
            <label for="network_path" id="l_net">网络路径</label>
            <select id="network_path">
              <option value="unknown" id="n_unk">不确定 (Unknown)</option>
              <option value="lan" id="n_lan">同局域网直连 (LAN)</option>
              <option value="p2p" id="n_p2p">跨网 P2P 直连</option>
              <option value="relay" id="n_relay">公网中继 (Relay)</option>
              <option value="vpn" id="n_vpn">虚拟组网 (Tailscale / ZeroTier 等)</option>
              <option value="self_hosted" id="n_self">自建服务器 (Self-Hosted)</option>
            </select>
          </div>
        </div>

        <div class="field">
          <label for="related_issue_number" id="l_issue">关联已有 Issue 编号（可选，跟帖时填写数字）</label>
          <input type="number" id="related_issue_number" min="1" max="999999" placeholder="例如 53" />
        </div>

        <div class="field">
          <label for="markdown_body" id="l_body">详细描述 / AI 生成的排查报告 *</label>
          <textarea id="markdown_body" required maxlength="24000" placeholder="在此粘贴 AI 助手帮你整理好的报告，或填写复现步骤、实际表现和诊断日志..."></textarea>
        </div>

        <div class="actions">
          <button type="submit" class="btn-primary" id="submitBtn">确认匿名提交</button>
          <button type="button" class="btn-secondary" id="redactBtn">一键隐私脱敏检查</button>
        </div>

        <div id="resultBox" class="result"></div>
      </form>
    </div>
  </div>

  <script>
    (function () {
      const I18N = {
        zh: {
          t_title: "匿名问题反馈",
          t_sub: "无需 GitHub 账号。建议先将官方引导链接发给豆包、ChatGPT、Claude 或 WorkBuddy 协助排查，再将生成的脱敏报告在此确认提交。",
          t_banner: "隐私提醒：提交前请确认正文不包含 9 位设备码、访问密码、openuu:// 连接串或自建 Token。可点下方「一键隐私脱敏检查」自动掩码。",
          l_type: "反馈类型",
          opt_bug: "Bug 故障报告",
          opt_comment: "补充已有 Issue",
          opt_feature: "功能建议 / 平台适配",
          l_cat: "问题分类",
          c_conn: "1. 连接失败 / 掉线 / 卡同步",
          c_black: "2. 黑屏 / 窗口拉不起 / 锁屏熄屏",
          c_perf: "3. 画面模糊 / 卡顿延迟 / 功耗高",
          c_input: "4. 键盘打字 / 快捷键 / 剪贴板文件",
          c_mouse: "5. 鼠标偏移 / 滚轮 / 触控与 Snug",
          c_av: "6. 安装失败 / 杀软误报 / 启动闪退",
          c_self: "7. 自建节点 / 端口 / 代理兼容",
          c_feat: "8. 功能建议 / 新系统适配",
          l_summary: "问题标题 *",
          l_cver: "控制端 OpenUU 版本",
          l_hver: "被控端 OpenUU 版本",
          l_cos: "控制端系统与设备",
          l_hos: "被控端系统与缩放比例",
          l_mode: "远控模式",
          m_single: "单应用独立窗口 (Single Window)",
          m_full: "整屏桌面 (Full Desktop)",
          m_na: "不适用 (N/A)",
          l_net: "网络路径",
          n_unk: "不确定 (Unknown)",
          n_lan: "同局域网直连 (LAN)",
          n_p2p: "跨网 P2P 直连",
          n_relay: "公网中继 (Relay)",
          n_vpn: "虚拟组网 (Tailscale / ZeroTier 等)",
          n_self: "自建服务器 (Self-Hosted)",
          l_issue: "关联已有 Issue 编号（可选）",
          l_body: "详细描述 / AI 生成的排查报告 *",
          submitBtn: "确认匿名提交",
          submitting: "正在提交...",
          redactBtn: "一键隐私脱敏检查",
          redactedMsg: "已完成脱敏扫描（已自动掩码识别到的连接串、9 位设备码或公网 IP）。",
          okPrefix: "匿名提交成功！你的回执编号：",
          errPrefix: "提交失败："
        },
        en: {
          t_title: "Anonymous Issue Submission",
          t_sub: "No GitHub account required. Tip: share our AI troubleshooting guide with ChatGPT, Claude, WorkBuddy, or Doubao first, then review and submit the redacted report here.",
          t_banner: "Privacy Notice: Make sure no 9-digit device codes, access PINs, openuu:// tickets, or private tokens remain below. Click 'Run Privacy Redaction' to auto-mask.",
          l_type: "Report Type",
          opt_bug: "Bug Report",
          opt_comment: "Follow-up on Existing Issue",
          opt_feature: "Feature Request / Platform Support",
          l_cat: "Category",
          c_conn: "1. Cannot connect / disconnects / stuck syncing",
          c_black: "2. Black screen / missing window / lock or sleep",
          c_perf: "3. Blurry video / lag / high CPU or battery",
          c_input: "4. Keyboard / shortcuts / clipboard & file sync",
          c_mouse: "5. Mouse offset / wheel / mobile touch & Snug",
          c_av: "6. Install failure / antivirus false alarm / crash",
          c_self: "7. Self-hosted server / custom ports / proxy",
          c_feat: "8. Feature request / new OS support",
          l_summary: "Title *",
          l_cver: "Controller OpenUU Version",
          l_hver: "Host OpenUU Version",
          l_cos: "Controller OS & Device",
          l_hos: "Host OS & Display Scaling",
          l_mode: "Remote Mode",
          m_single: "Single-App Window",
          m_full: "Full Desktop",
          m_na: "N/A",
          l_net: "Network Path",
          n_unk: "Unknown",
          n_lan: "Same-LAN Direct",
          n_p2p: "WAN P2P Direct",
          n_relay: "Public Relay",
          n_vpn: "Virtual LAN (Tailscale / ZeroTier)",
          n_self: "Self-Hosted Server",
          l_issue: "Related Existing Issue # (Optional)",
          l_body: "Detailed Report / AI Triage Markdown *",
          submitBtn: "Submit Anonymously",
          submitting: "Submitting...",
          redactBtn: "Run Privacy Redaction",
          redactedMsg: "Privacy scan completed (masked detected openuu:// tickets, 9-digit codes, or public IPs).",
          okPrefix: "Submitted anonymously! Your receipt ID: ",
          errPrefix: "Submission failed: "
        }
      };

      let lang = (navigator.language || "").toLowerCase().startsWith("zh") ? "zh" : "en";

      function applyLang() {
        const dict = I18N[lang];
        document.documentElement.lang = lang === "zh" ? "zh-CN" : "en";
        Object.keys(dict).forEach((k) => {
          const el = document.getElementById(k);
          if (el) el.textContent = dict[k];
        });
      }

      document.getElementById("langBtn").addEventListener("click", () => {
        lang = lang === "zh" ? "en" : "zh";
        applyLang();
      });

      function redactClientText(str) {
        if (!str) return "";
        return str
          .replace(/openuu:\\/\\/[^\\s"'<>)\`\\]]+/gi, "openuu://<REDACTED>")
          .replace(/\\bBearer\\s+[A-Za-z0-9._~+/=-]{12,}/gi, "Bearer <REDACTED>")
          .replace(/\\b\\d{3}[\\s-]\\d{3}[\\s-]\\d{3}\\b/g, "<REDACTED_CODE>")
          .replace(/\\b(?!(?:10|127)\\.)(?!(?:192\\.168)\\.)(?!(?:172\\.(?:1[6-9]|2\\d|3[01]))\\.)(?:\\d{1,3}\\.){3}\\d{1,3}\\b/g, "<REDACTED_IP>");
      }

      // Prefill from URL #hash parameters (never transmitted in GET headers)
      function prefillFromHash() {
        const rawHash = window.location.hash ? window.location.hash.slice(1) : "";
        if (!rawHash) return;
        const params = new URLSearchParams(rawHash);
        let obj = {};
        if (params.get("data")) {
          try {
            const b64 = params.get("data").replace(/-/g, "+").replace(/_/g, "/");
            const bin = atob(b64);
            const bytes = Uint8Array.from(bin, (c) => c.charCodeAt(0));
            obj = JSON.parse(new TextDecoder().decode(bytes));
          } catch (_) {}
        }
        const map = {
          title: params.get("title") || obj.title,
          category: params.get("category") || obj.category,
          report_type: params.get("type") || params.get("report_type") || obj.report_type,
          related_issue_number: params.get("issue") || params.get("related_issue_number") || obj.related_issue_number,
          client_version: params.get("client_ver") || params.get("client_version") || obj.client_version,
          host_version: params.get("host_ver") || params.get("host_version") || obj.host_version,
          client_os: params.get("client_os") || obj.client_os,
          host_os: params.get("host_os") || obj.host_os,
          mode: params.get("mode") || obj.mode,
          network_path: params.get("net") || params.get("network_path") || obj.network_path,
          markdown_body: params.get("body") || params.get("markdown_body") || obj.markdown_body
        };
        Object.keys(map).forEach((id) => {
          const el = document.getElementById(id);
          if (el && map[id] !== undefined && map[id] !== null && String(map[id]).trim() !== "") {
            el.value = String(map[id]);
          }
        });
      }

      document.getElementById("redactBtn").addEventListener("click", () => {
        const bodyEl = document.getElementById("markdown_body");
        const titleEl = document.getElementById("title");
        bodyEl.value = redactClientText(bodyEl.value);
        titleEl.value = redactClientText(titleEl.value);
        const box = document.getElementById("resultBox");
        box.className = "result ok";
        box.textContent = I18N[lang].redactedMsg;
      });

      document.getElementById("reportForm").addEventListener("submit", async (e) => {
        e.preventDefault();
        const btn = document.getElementById("submitBtn");
        const box = document.getElementById("resultBox");
        btn.disabled = true;
        btn.textContent = I18N[lang].submitting;
        box.className = "result";
        box.style.display = "none";

        const issueRaw = document.getElementById("related_issue_number").value.trim();
        const payload = {
          schema_version: 1,
          report_type: document.getElementById("report_type").value,
          category: document.getElementById("category").value,
          title: document.getElementById("title").value.trim(),
          client_version: document.getElementById("client_version").value.trim(),
          host_version: document.getElementById("host_version").value.trim(),
          client_os: document.getElementById("client_os").value.trim(),
          host_os: document.getElementById("host_os").value.trim(),
          mode: document.getElementById("mode").value,
          network_path: document.getElementById("network_path").value,
          related_issue_number: issueRaw ? Number(issueRaw) : null,
          user_locale: navigator.language || lang,
          agent_name: "web-form",
          markdown_body: document.getElementById("markdown_body").value.trim(),
          website_url: document.getElementById("website_url").value
        };

        try {
          const resp = await fetch("/v1/issue-report", {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(payload)
          });
          const data = await resp.json().catch(() => ({}));
          if (!resp.ok || !data.ok) {
            throw new Error(data.message || data.error || ("HTTP " + resp.status));
          }
          box.className = "result ok";
          box.textContent = "";
          box.append(document.createTextNode(I18N[lang].okPrefix));
          const codeEl = document.createElement("code");
          codeEl.textContent = data.report_id;
          box.append(codeEl);
        } catch (err) {
          box.className = "result err";
          box.textContent = I18N[lang].errPrefix + (err && err.message ? err.message : String(err));
        } finally {
          btn.disabled = false;
          btn.textContent = I18N[lang].submitBtn;
        }
      });

      applyLang();
      prefillFromHash();
    })();
  </script>
</body>
</html>`;
}

export async function handleIssueReportRoute(request, reqUrl, path, env) {
  if (request.method === "OPTIONS") {
    return new Response(null, {
      status: 204,
      headers: issueReportCorsHeaders(),
    });
  }

  if (path === "/v1/issue-report") {
    if (request.method === "GET" || request.method === "HEAD") {
      return new Response(request.method === "HEAD" ? null : renderIssueReportHtml(), {
        status: 200,
        headers: {
          "content-type": "text/html; charset=utf-8",
          "cache-control": "public, max-age=300",
          "content-security-policy":
            "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'self'; frame-ancestors 'none'",
          "x-content-type-options": "nosniff",
        },
      });
    }
    if (request.method === "POST") {
      return handleSubmitIssueReport(request, env);
    }
    return reportJsonResponse({ ok: false, error: "method_not_allowed" }, 405);
  }

  if (path === "/v1/issue-report/admin" || path.startsWith("/v1/issue-report/admin/")) {
    const subPath = path.slice("/v1/issue-report/admin".length);
    return handleAdminIssueReports(request, reqUrl, subPath, env);
  }

  return reportJsonResponse({ ok: false, error: "not_found" }, 404);
}
