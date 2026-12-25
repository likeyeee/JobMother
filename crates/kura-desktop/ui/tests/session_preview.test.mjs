import test from "node:test";
import assert from "node:assert/strict";
import { inspectSessionPayload } from "../modules/session_preview.js";

test("empty and garbage inputs are invalid", () => {
  assert.deepEqual(inspectSessionPayload(""), {
    format: "empty",
    formatLabel: "等待粘贴",
    cookieCount: 0,
    hasUserAgent: false,
    valid: false,
  });
  assert.equal(inspectSessionPayload("   \n\t ").format, "empty");
  assert.equal(inspectSessionPayload("hello world").valid, false);
  assert.equal(inspectSessionPayload("{not valid json").valid, false);
  assert.equal(inspectSessionPayload('{"foo": 123}').valid, false);
});

test("parses bash Copy as cURL with -b and -H Cookie/User-Agent", () => {
  const curl = `curl 'https://www.zhipin.com/wapi/zpgeek/search/joblist.json' \\
    -H 'User-Agent: Mozilla/5.0 Chrome/131.0' \\
    -b 'wt2=abc123; __zp_stoken__=xyz; __c=1234'`;
  const r = inspectSessionPayload(curl);
  assert.equal(r.format, "curl");
  assert.equal(r.cookieCount, 3);
  assert.equal(r.hasUserAgent, true);
  assert.equal(r.valid, true);
  assert.ok(Object.isFrozen(r));
});

test("parses Windows cmd ^-escaped Copy as cURL", () => {
  const cmdCurl = `curl ^"https://www.zhipin.com/web/geek/jobs^" ^\r\n  -H ^"cookie: wt2=v1; zp_at=v2^" ^\r\n  -H ^"user-agent: Mozilla/5.0 Edg/131.0^"`;
  const r = inspectSessionPayload(cmdCurl);
  assert.equal(r.format, "curl");
  assert.equal(r.cookieCount, 2);
  assert.equal(r.hasUserAgent, true);
  assert.equal(r.valid, true);
});

test("parses Cookie JSON array and Playwright storageState", () => {
  const arr = JSON.stringify([
    { name: "wt2", value: "aaa", domain: ".zhipin.com" },
    { name: "__zp_stoken__", value: "bbb", domain: ".zhipin.com" },
    { name: "", value: "ignored" },
  ]);
  const r1 = inspectSessionPayload(arr);
  assert.equal(r1.format, "json");
  assert.equal(r1.cookieCount, 2);
  assert.equal(r1.valid, true);

  const ss = JSON.stringify({
    cookies: [{ name: "lt_auth", value: "ccc", domain: ".liepin.com" }],
    origins: [],
  });
  const r2 = inspectSessionPayload(ss);
  assert.equal(r2.format, "storage_state");
  assert.equal(r2.cookieCount, 1);
  assert.equal(r2.valid, true);
});

test("parses raw Cookie header and semicolon cookie pairs", () => {
  const r1 = inspectSessionPayload("Cookie: wt2=abc; __zp_stoken__=def; __zp_stoken__=dup");
  assert.equal(r1.format, "cookie_header");
  assert.equal(r1.cookieCount, 2);
  assert.equal(r1.valid, true);

  const r2 = inspectSessionPayload("a=1; b=2; c=3");
  assert.equal(r2.format, "cookie_header");
  assert.equal(r2.cookieCount, 3);
  assert.equal(r2.valid, true);
});
