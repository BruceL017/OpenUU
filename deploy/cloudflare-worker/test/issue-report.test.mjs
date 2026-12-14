import test from "node:test";
import assert from "node:assert/strict";
import worker from "../src/index.js";
import {
  sanitizeSensitiveText,
  validateAndNormalizeReportPayload,
} from "../src/issue-report.js";

/**
 * Minimal in-memory D1 mock supporting `anonymous_issue_reports` and `rate_limits`.
 */
function createMockD1() {
  const reports = new Map();
  const rateLimits = new Map();

  function makeStmt(sql, bound = []) {
    const norm = sql.replace(/\s+/g, " ").trim();
    return {
      bind(...args) {
        return makeStmt(sql, args);
      },
      async run() {
        if (
          norm.startsWith("CREATE TABLE") ||
          norm.startsWith("CREATE INDEX") ||
          norm.startsWith("DROP INDEX") ||
          norm.startsWith("ALTER TABLE")
        ) {
          return { meta: { changes: 0 } };
        }
        if (norm.startsWith("INSERT INTO rate_limits")) {
          const [key, count, winStart, lockedUntil] = bound;
          rateLimits.set(key, {
            ip_hash: key,
            fail_count: count,
            window_start_ms: winStart,
            locked_until_ms: lockedUntil,
          });
          return { meta: { changes: 1 } };
        }
        if (norm.startsWith("INSERT INTO anonymous_issue_reports")) {
          const [
            report_id,
            report_type,
            related_issue_number,
            category,
            title,
            user_locale,
            client_version,
            host_version,
            client_os,
            host_os,
            mode,
            network_path,
            agent_name,
            markdown_body,
            ip_hash,
            created_at_ms,
            updated_at_ms,
          ] = bound;
          reports.set(report_id, {
            report_id,
            status: "open",
            report_type,
            related_issue_number,
            category,
            title,
            user_locale,
            client_version,
            host_version,
            client_os,
            host_os,
            mode,
            network_path,
            agent_name,
            markdown_body,
            ip_hash,
            github_issue_url: "",
            admin_note: "",
            created_at_ms,
            updated_at_ms,
          });
          return { meta: { changes: 1 } };
        }
        if (norm.startsWith("UPDATE anonymous_issue_reports SET")) {
          const id = bound[bound.length - 1];
          const row = reports.get(id);
          if (!row) return { meta: { changes: 0 } };
          let idx = 0;
          if (norm.includes("status = ?")) row.status = bound[idx++];
          if (norm.includes("github_issue_url = ?")) row.github_issue_url = bound[idx++];
          if (norm.includes("admin_note = ?")) row.admin_note = bound[idx++];
          if (norm.includes("updated_at_ms = ?")) row.updated_at_ms = bound[idx++];
          return { meta: { changes: 1 } };
        }
        if (norm.startsWith("DELETE FROM anonymous_issue_reports")) {
          const existed = reports.delete(bound[0]);
          return { meta: { changes: existed ? 1 : 0 } };
        }
        throw new Error(`Unhandled run() SQL: ${norm}`);
      },
      async first() {
        if (norm.includes("FROM rate_limits WHERE ip_hash = ?")) {
          return rateLimits.get(bound[0]) || null;
        }
        if (norm.includes("FROM anonymous_issue_reports WHERE report_id = ?")) {
          return reports.get(bound[0]) || null;
        }
        return null;
      },
      async all() {
        if (norm.includes("GROUP BY status")) {
          const map = new Map();
          for (const r of reports.values()) {
            map.set(r.status, (map.get(r.status) || 0) + 1);
          }
          return {
            results: Array.from(map.entries()).map(([status, cnt]) => ({ status, cnt })),
          };
        }
        if (norm.includes("FROM anonymous_issue_reports")) {
          let list = Array.from(reports.values());
          let idx = 0;
          if (norm.includes("status = ?")) {
            const st = bound[idx++];
            list = list.filter((r) => r.status === st);
          }
          if (norm.includes("category = ?")) {
            const cat = bound[idx++];
            list = list.filter((r) => r.category === cat);
          }
          const limit = bound[idx++] || 50;
          const offset = bound[idx++] || 0;
          list.sort((a, b) => b.created_at_ms - a.created_at_ms);
          return { results: list.slice(offset, offset + limit) };
        }
        return { results: [] };
      },
    };
  }

  return {
    reports,
    rateLimits,
    prepare(sql) {
      return makeStmt(sql);
    },
    async batch(stmts) {
      const out = [];
      for (const s of stmts) out.push(await s.run());
      return out;
    },
  };
}

test("sanitizeSensitiveText masks openuu tickets, bearer tokens, labeled device codes, and PINs", () => {
  const dirty = [
    "Ticket: openuu://eyJendpoint_id_secret_12345",
    "Header Authorization: Bearer super_secret_relay_token_999",
    "设备码：123 456 789",
    "Device Code: 987-654-321",
    "访问密码: mySecret88",
    "PIN: 654321",
  ].join("\n");

  const clean = sanitizeSensitiveText(dirty);
  assert.ok(!clean.includes("eyJendpoint_id_secret_12345"));
  assert.ok(!clean.includes("super_secret_relay_token_999"));
  assert.ok(!clean.includes("123 456 789"));
  assert.ok(!clean.includes("987-654-321"));
  assert.ok(!clean.includes("mySecret88"));
  assert.ok(!clean.includes("654321"));
  assert.ok(clean.includes("openuu://<REDACTED>"));
});

test("validateAndNormalizeReportPayload rejects honeypot spam and short payloads", () => {
  const spam = validateAndNormalizeReportPayload({
    title: "Valid looking title",
    markdown_body: "Long enough markdown body with details 1234567890",
    website_url: "https://spam.example",
  });
  assert.equal(spam.ok, false);
  assert.equal(spam.error, "spam_detected");

  const shortTitle = validateAndNormalizeReportPayload({
    title: "hi",
    markdown_body: "Long enough markdown body with details 1234567890",
  });
  assert.equal(shortTitle.ok, false);
  assert.equal(shortTitle.error, "title_too_short");
});

test("GET /v1/issue-report serves bilingual HTML form with CSP", async () => {
  const db = createMockD1();
  const resp = await worker.fetch(
    new Request("https://openuu.1kb.ren/v1/issue-report", { method: "GET" }),
    { DB: db },
    {}
  );
  assert.equal(resp.status, 200);
  assert.match(resp.headers.get("content-type") || "", /text\/html/);
  assert.ok(resp.headers.get("content-security-policy")?.includes("default-src 'none'"));
  const html = await resp.text();
  assert.ok(html.includes("Anonymous Issue Submission"));
  assert.ok(html.includes("匿名问题反馈"));
});

test("POST /v1/issue-report stores sanitized report, enforces rate limit, and supports admin CRUD", async () => {
  const db = createMockD1();
  const env = { DB: db, OPS_STATS_TOKEN: "admin-secret-token-12345" };

  const submitReq = () =>
    new Request("https://openuu.1kb.ren/v1/issue-report", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "cf-connecting-ip": "198.51.100.42",
      },
      body: JSON.stringify({
        report_type: "bug",
        category: "black_screen",
        title: "[Bug][Win11 -> macOS] Window black screen after Dock wake",
        client_version: "v0.11.0",
        host_version: "v0.11.0",
        client_os: "Windows 11 24H2 x64",
        host_os: "macOS 15.4 arm64",
        mode: "single_window",
        network_path: "lan",
        user_locale: "zh-CN",
        agent_name: "Claude",
        markdown_body:
          "### Summary\nBlack screen when reopening window. Accidental leak: openuu://secret_ticket_xyz and 设备码: 111 222 333",
      }),
    });

  const resp1 = await worker.fetch(submitReq(), env, {});
  assert.equal(resp1.status, 201);
  const body1 = await resp1.json();
  assert.equal(body1.ok, true);
  assert.match(body1.report_id, /^OIR-\d{8}-[0-9A-F]{8}$/);

  // Unauthorized admin call should return 401
  const unauth = await worker.fetch(
    new Request("https://openuu.1kb.ren/v1/issue-report/admin", {
      headers: { Authorization: "Bearer wrong-token" },
    }),
    env,
    {}
  );
  assert.equal(unauth.status, 401);

  // Authorized admin get verifies secret redaction and stored fields
  const getResp = await worker.fetch(
    new Request(`https://openuu.1kb.ren/v1/issue-report/admin/${body1.report_id}`, {
      headers: { Authorization: "Bearer admin-secret-token-12345" },
    }),
    env,
    {}
  );
  assert.equal(getResp.status, 200);
  const getJson = await getResp.json();
  assert.ok(!getJson.report.markdown_body.includes("secret_ticket_xyz"));
  assert.ok(!getJson.report.markdown_body.includes("111 222 333"));
  assert.equal(getJson.report.status, "open");

  // Patch status -> promoted
  const patchResp = await worker.fetch(
    new Request(`https://openuu.1kb.ren/v1/issue-report/admin/${body1.report_id}`, {
      method: "PATCH",
      headers: {
        Authorization: "Bearer admin-secret-token-12345",
        "content-type": "application/json",
      },
      body: JSON.stringify({
        status: "promoted",
        github_issue_url: "https://github.com/onekb/OpenUU/issues/68",
      }),
    }),
    env,
    {}
  );
  assert.equal(patchResp.status, 200);

  // Consume remaining 5 quota slots (total 6 allowed per 15m), 7th must return 429
  for (let i = 2; i <= 6; i++) {
    const r = await worker.fetch(submitReq(), env, {});
    assert.equal(r.status, 201);
  }
  const rlResp = await worker.fetch(submitReq(), env, {});
  assert.equal(rlResp.status, 429);

  // Delete first report
  const delResp = await worker.fetch(
    new Request(`https://openuu.1kb.ren/v1/issue-report/admin/${body1.report_id}`, {
      method: "DELETE",
      headers: { Authorization: "Bearer admin-secret-token-12345" },
    }),
    env,
    {}
  );
  assert.equal(delResp.status, 200);
});
