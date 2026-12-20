// cloudflare-tmail-worker/worker.js
// Self-hosted Cloudflare Email Routing Catch-All Worker dengan API 100% identik tmailgo.com.
// Tanpa dependensi npm — siap ditempel langsung di Cloudflare Dashboard atau deploy via Wrangler.
//
// Binding wajib:
//   - KV Namespace: TMAIL_KV
// Environment variables (opsional):
//   - DOMAINS        : daftar domain dipisah koma, mis. "alamsari.my.id,lapakumah.com"
//   - API_KEY        : kunci rahasia opsional (dikirim via header X-API-Key / X-Worker-Secret)
//   - RETENTION_DAYS : lama simpan pesan dalam hari (default: 7)

const FIRST_NAMES = [
  "adi", "agung", "alif", "amelia", "andi", "anisa", "arif", "ayu", "bagas", "bayu",
  "bima", "budi", "citra", "clara", "dani", "dewi", "dimas", "dina", "eko", "elsa",
  "fajar", "farah", "fikri", "galih", "gita", "hadi", "hana", "hendra", "ilham", "indah",
  "intan", "irfan", "jaya", "kartika", "kevin", "lina", "maya", "nabila", "nadia", "nanda",
  "putra", "putri", "rafi", "rahma", "rendi", "reza", "rina", "rizky", "sari", "siti",
  "tari", "tiara", "wahyu", "wulan", "yoga", "yusuf", "zahra", "zaki",
];

const LAST_NAMES = [
  "pratama", "saputra", "wijaya", "kusuma", "santoso", "hidayat", "nugroho", "ramadhan",
  "lestari", "permata", "utama", "maulana", "setiawan", "kurniawan", "wibowo", "firmansyah",
  "rahmawati", "handayani", "anggraini", "purnama", "hakim", "fauzi", "gunawan", "siregar",
  "nasution", "hartono", "sutanto", "prasetyo", "utami", "safitri", "amalia", "kartini",
];

const MAX_MESSAGES_PER_BOX = 100;

function corsHeaders() {
  return {
    "access-control-allow-origin": "*",
    "access-control-allow-methods": "GET, POST, PATCH, DELETE, OPTIONS",
    "access-control-allow-headers":
      "content-type, authorization, x-api-key, x-worker-secret, x-mailbox-token, x-mailbox-password, x-generation-request-id",
  };
}

function jsonResp(data, status = 200, extraHeaders = {}) {
  return new Response(JSON.stringify(data), {
    status,
    headers: {
      "content-type": "application/json; charset=utf-8",
      "cache-control": "no-store",
      ...corsHeaders(),
      ...extraHeaders,
    },
  });
}

function randomHex(bytes = 16) {
  const arr = new Uint8Array(bytes);
  crypto.getRandomValues(arr);
  return Array.from(arr, (b) => b.toString(16).padStart(2, "0")).join("");
}

function randomInt(max) {
  const arr = new Uint32Array(1);
  crypto.getRandomValues(arr);
  return arr[0] % max;
}

function randomStrongPassword() {
  const b = randomHex(6);
  const n = 10 + randomInt(89);
  return `Zx${b.slice(0, 6)}*Aa${n}${b.slice(6, 10)}`;
}

async function sha256Hex(text) {
  const enc = new TextEncoder().encode(text);
  const digest = await crypto.subtle.digest("SHA-256", enc);
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

function normalizeDomain(raw) {
  let s = String(raw || "").trim().toLowerCase();
  if (!s) return "";
  if (s.includes("://")) s = s.split("://")[1] || "";
  if (s.includes("@")) s = s.split("@").pop() || "";
  s = s.split("/")[0].split(":")[0].replace(/^\.+|\.+$/g, "").trim();
  if (s.length < 4 || !s.includes(".") || s.includes("..")) return "";
  if (!/^[a-z0-9.-]+$/.test(s)) return "";
  return s;
}

function normalizeEmail(raw) {
  const s = String(raw || "").trim().toLowerCase();
  const at = s.lastIndexOf("@");
  if (at <= 0 || at === s.length - 1) return "";
  const local = s.slice(0, at).replace(/[^a-z0-9._+-]/g, "");
  const dom = normalizeDomain(s.slice(at + 1));
  if (!local || !dom) return "";
  return `${local}@${dom}`;
}

function generateLocalPart() {
  const f = FIRST_NAMES[randomInt(FIRST_NAMES.length)];
  const l = LAST_NAMES[randomInt(LAST_NAMES.length)];
  const sep = [".", "_", ""][randomInt(3)];
  const num = 12 + randomInt(986);
  return `${f}${sep}${l}${num}`;
}

function retentionTtlSeconds(env) {
  const days = Number(env?.RETENTION_DAYS || 7);
  const clamped = Number.isFinite(days) ? Math.min(30, Math.max(1, Math.floor(days))) : 7;
  return clamped * 86400;
}

function checkApiKey(request, env) {
  const configured = String(env?.API_KEY || "").trim();
  if (!configured) return true;
  const sent =
    request.headers.get("x-api-key") ||
    request.headers.get("x-worker-secret") ||
    "";
  return sent.trim() === configured;
}

async function getKvJson(kv, key, fallback = null) {
  if (!kv) return fallback;
  const raw = await kv.get(key);
  if (!raw) return fallback;
  try {
    return JSON.parse(raw);
  } catch {
    return fallback;
  }
}

function encodeCapability(domains) {
  const payload = JSON.stringify({ d: domains, exp: Date.now() + 180_000 });
  return `cap_${btoa(payload).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "")}`;
}

function decodeCapability(cap) {
  const raw = String(cap || "").trim();
  if (!raw.startsWith("cap_")) return null;
  try {
    const b64 = raw.slice(4).replace(/-/g, "+").replace(/_/g, "/");
    const parsed = JSON.parse(atob(b64));
    if (!parsed || !Array.isArray(parsed.d) || parsed.d.length === 0) return null;
    if (typeof parsed.exp === "number" && Date.now() > parsed.exp) return null;
    return parsed.d.map(normalizeDomain).filter(Boolean);
  } catch {
    return null;
  }
}

// Gunakan kv.list() (TIDAK terkena negative edge cache 60 dtk seperti kv.get("idx:...")!)
// agar email verifikasi yang baru masuk langsung terbaca dalam ~1 detik.
async function listRecipientMessages(kv, recipient) {
  const prefix = `msg:${recipient}:`;
  const listed = await kv.list({ prefix, limit: MAX_MESSAGES_PER_BOX });
  const emails = [];
  for (const k of listed.keys || []) {
    if (k.metadata && k.metadata.id) {
      emails.push(k.metadata);
    } else {
      const legacy = await getKvJson(kv, k.name, null);
      if (legacy && legacy.id) {
        emails.push({
          id: legacy.id,
          sender: legacy.sender || "",
          sender_name: legacy.sender_name || "",
          subject: legacy.subject || "",
          preview: legacy.preview || "",
          is_read: Boolean(legacy.is_read),
          received_at: legacy.received_at || "",
        });
      }
    }
  }
  emails.sort((a, b) => String(b.received_at || "").localeCompare(String(a.received_at || "")));
  return emails;
}

async function listAllDomains(env) {
  const set = new Set();
  const envRaw = String(env?.DOMAINS || "");
  for (const part of envRaw.split(/[\s,;]+/)) {
    const d = normalizeDomain(part);
    if (d) set.add(d);
  }
  const kvCustom = await getKvJson(env?.TMAIL_KV, "domains:custom", []);
  if (Array.isArray(kvCustom)) {
    for (const part of kvCustom) {
      const d = normalizeDomain(part);
      if (d) set.add(d);
    }
  }
  const kvAuto = await getKvJson(env?.TMAIL_KV, "domains:auto", []);
  if (Array.isArray(kvAuto)) {
    for (const part of kvAuto) {
      const d = normalizeDomain(part);
      if (d) set.add(d);
    }
  }
  return Array.from(set).sort();
}

async function rememberDomain(kv, key, domain) {
  if (!kv || !domain) return;
  const existing = await getKvJson(kv, key, []);
  const list = Array.isArray(existing) ? existing : [];
  if (!list.includes(domain)) {
    list.push(domain);
    await kv.put(key, JSON.stringify(list));
  }
}

// ---------------------------------------------------------------------------
// RFC822 / MIME Parser (ringan, tanpa dependensi eksternal)
// ---------------------------------------------------------------------------

function decodeQuotedPrintable(input) {
  const softFixed = String(input || "").replace(/=\r?\n/g, "");
  return softFixed.replace(/(?:=[0-9A-Fa-f]{2})+/g, (seq) => {
    const bytes = [];
    for (const hex of seq.split("=")) {
      if (hex) bytes.push(parseInt(hex, 16));
    }
    try {
      return new TextDecoder("utf-8", { fatal: false }).decode(new Uint8Array(bytes));
    } catch {
      return seq;
    }
  });
}

function decodeBase64Utf8(input) {
  const compact = String(input || "").replace(/\s+/g, "");
  if (!compact) return "";
  try {
    const bin = atob(compact);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    return new TextDecoder("utf-8", { fatal: false }).decode(bytes);
  } catch {
    return input;
  }
}

function decodeRfc2047(val) {
  const s = String(val || "");
  if (!s.includes("=?")) return s;
  return s
    .replace(/(=\?[^?]+\?[BbQq]\?[^?]*\?=)\s+(?==\?[^?]+\?[BbQq]\?[^?]*\?=)/g, "$1")
    .replace(/=\?([^?]+)\?([BbQq])\?([^?]*)\?=/g, (_, _cs, enc, data) => {
      if (String(enc).toUpperCase() === "B") return decodeBase64Utf8(data);
      return decodeQuotedPrintable(String(data).replace(/_/g, " "));
    });
}

function splitHeadersBody(raw) {
  const crlf = raw.indexOf("\r\n\r\n");
  if (crlf >= 0) return [raw.slice(0, crlf), raw.slice(crlf + 4)];
  const lf = raw.indexOf("\n\n");
  if (lf >= 0) return [raw.slice(0, lf), raw.slice(lf + 2)];
  return [raw, ""];
}

function parseHeaders(headerBlock) {
  const map = {};
  let lastKey = "";
  for (const rawLine of headerBlock.split(/\r?\n/)) {
    if ((rawLine.startsWith(" ") || rawLine.startsWith("\t")) && lastKey) {
      map[lastKey] = `${map[lastKey]} ${rawLine.trim()}`;
    } else {
      const idx = rawLine.indexOf(":");
      if (idx > 0) {
        lastKey = rawLine.slice(0, idx).trim().toLowerCase();
        map[lastKey] = rawLine.slice(idx + 1).trim();
      }
    }
  }
  return map;
}

function extractBoundary(contentType) {
  const m = /boundary\s*=\s*(?:"([^"]+)"|([^\s;]+))/i.exec(contentType || "");
  return m ? (m[1] || m[2] || "").trim() : "";
}

function decodePartRecursive(raw, depth, acc) {
  if (depth > 5) return;
  const [hdrBlock, body] = splitHeadersBody(raw);
  const hdrs = parseHeaders(hdrBlock);
  const ct = (hdrs["content-type"] || "text/plain").toLowerCase();
  const cte = (hdrs["content-transfer-encoding"] || "").toLowerCase();

  if (ct.includes("multipart/")) {
    const boundary = extractBoundary(hdrs["content-type"] || "");
    if (boundary) {
      const parts = body.split(`--${boundary}`).slice(1);
      for (const p of parts) {
        if (p.startsWith("--")) break;
        const trimmed = p.replace(/^[\r\n]+/, "");
        if (trimmed) decodePartRecursive(trimmed, depth + 1, acc);
      }
      return;
    }
  }

  let decoded = body;
  if (cte.includes("base64")) {
    decoded = decodeBase64Utf8(body);
  } else if (cte.includes("quoted-printable")) {
    decoded = decodeQuotedPrintable(body);
  }

  if (ct.includes("text/html")) {
    acc.html.push(decoded);
  } else if (ct.includes("text/plain") || !ct.includes("/")) {
    acc.text.push(decoded);
  }
}

function parseSender(fromHeader, fallbackFrom) {
  const raw = decodeRfc2047(fromHeader || fallbackFrom || "");
  const m = /^(.*?)\s*<([^>]+)>$/.exec(raw.trim());
  if (m) {
    return {
      senderName: m[1].replace(/^["']|["']$/g, "").trim(),
      sender: m[2].trim().toLowerCase(),
    };
  }
  return {
    senderName: "",
    sender: raw.trim().toLowerCase(),
  };
}

function stripHtmlPreview(html) {
  return String(html || "")
    .replace(/<style[\s\S]*?<\/style>/gi, " ")
    .replace(/<script[\s\S]*?<\/script>/gi, " ")
    .replace(/<[^>]+>/g, " ")
    .replace(/\s+/g, " ")
    .trim();
}

async function readStreamText(stream, maxBytes = 512 * 1024) {
  const reader = stream.getReader();
  const chunks = [];
  let total = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) break;
    if (value) {
      const remain = maxBytes - total;
      if (remain <= 0) break;
      chunks.push(value.byteLength > remain ? value.slice(0, remain) : value);
      total += Math.min(value.byteLength, remain);
    }
  }
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const c of chunks) {
    merged.set(c, offset);
    offset += c.byteLength;
  }
  return new TextDecoder("utf-8", { fatal: false }).decode(merged);
}

// ---------------------------------------------------------------------------
// Mailbox & Auth Helpers (kompatibel tmailgo.com Web API + Developer API v1)
// ---------------------------------------------------------------------------

async function createOrUpsertMailbox(kv, email, password, ttlSec) {
  const token = `tmw_${randomHex(24)}`;
  const pwHash = await sha256Hex(`${email}:${password}`);
  const record = {
    email,
    password_hash: pwHash,
    token,
    created_at: new Date().toISOString(),
  };
  await kv.put(`mb:${email}`, JSON.stringify(record), { expirationTtl: Math.max(ttlSec, 30 * 86400) });
  return { email, password, token };
}

async function authorizeMailboxRead(request, env, recipient) {
  // Bila API_KEY cocok dan dikonfigurasi, izinkan baca langsung untuk integrasi trusted ZCode Rotator
  const configuredKey = String(env?.API_KEY || "").trim();
  const sentKey = (request.headers.get("x-api-key") || request.headers.get("x-worker-secret") || "").trim();
  if (configuredKey && sentKey === configuredKey) {
    return { ok: true, freshToken: "" };
  }

  const rec = await getKvJson(env?.TMAIL_KV, `mb:${recipient}`, null);
  if (!rec) {
    // Mode catch-all tanpa pre-signup: bila tidak ada API_KEY, izinkan akses baca bila token/password dikirim atau inbox terbuka
    return { ok: !configuredKey, freshToken: "" };
  }

  const authHdr = request.headers.get("authorization") || "";
  const bearer = authHdr.toLowerCase().startsWith("bearer ") ? authHdr.slice(7).trim() : "";
  const tok = (request.headers.get("x-mailbox-token") || bearer || "").trim();
  if (tok && tok === rec.token) {
    return { ok: true, freshToken: "" };
  }

  const pw = (request.headers.get("x-mailbox-password") || "").trim();
  if (pw) {
    const hash = await sha256Hex(`${recipient}:${pw}`);
    if (hash === rec.password_hash) {
      return { ok: true, freshToken: rec.token };
    }
  }
  return { ok: false, freshToken: "" };
}

export default {
  // 1) Cloudflare Email Routing Catch-All Handler (*@domain -> Worker ini)
  async email(message, env, _ctx) {
    const kv = env?.TMAIL_KV;
    if (!kv) return;

    const recipient = normalizeEmail(message.to);
    if (!recipient) return;

    const domain = recipient.split("@")[1] || "";
    if (domain) {
      await rememberDomain(kv, "domains:auto", domain);
    }

    const rawText = await readStreamText(message.raw);
    const [hdrBlock] = splitHeadersBody(rawText);
    const hdrs = parseHeaders(hdrBlock);

    const subject = decodeRfc2047(hdrs["subject"] || message.headers?.get?.("subject") || "(Tanpa Subjek)");
    const { sender, senderName } = parseSender(hdrs["from"], message.from);

    const acc = { text: [], html: [] };
    decodePartRecursive(rawText, 0, acc);
    const bodyText = acc.text.join("\n").trim();
    const bodyHtml = acc.html.join("\n").trim();
    const preview = (bodyText || stripHtmlPreview(bodyHtml)).replace(/\s+/g, " ").trim().slice(0, 180);

    // Gunakan timestamp terbalik agar kv.list() langsung mengembalikan pesan TERBARU lebih dulu.
    const revTs = String(Math.max(0, 9999999999999 - Date.now())).padStart(13, "0");
    const id = `${revTs}_${randomHex(5)}`;
    const receivedAt = new Date().toISOString();
    const ttl = retentionTtlSeconds(env);

    const fullMsg = {
      id,
      recipient,
      sender,
      sender_name: senderName,
      subject,
      preview,
      body_text: bodyText,
      body_html: bodyHtml,
      is_read: false,
      received_at: receivedAt,
    };

    const summary = {
      id,
      sender: sender.slice(0, 120),
      sender_name: senderName.slice(0, 80),
      subject: subject.slice(0, 160),
      preview: preview.slice(0, 180),
      is_read: false,
      received_at: receivedAt,
    };

    await kv.put(`msg:${recipient}:${id}`, JSON.stringify(fullMsg), {
      expirationTtl: ttl,
      metadata: summary,
    });
  },

  // 2) HTTP JSON API — 100% kompatibel tmailgo.com Web API & Developer API v1
  async fetch(request, env, _ctx) {
    if (request.method === "OPTIONS") {
      return new Response(null, { status: 204, headers: corsHeaders() });
    }

    const url = new URL(request.url);
    const path = url.pathname.replace(/\/+$/, "") || "/";
    const kv = env?.TMAIL_KV;

    if (request.method === "GET" && path === "/") {
      const domains = await listAllDomains(env);
      return new Response(
        `<!doctype html><meta charset="utf-8"><title>ZCode Tmail Worker</title>` +
          `<body style="font-family:system-ui;background:#1c1c1c;color:#ededed;padding:32px">` +
          `<h2>ZCode Tmail Worker Aktif</h2>` +
          `<p>KV Terhubung: <b>${kv ? "Ya" : "Belum (bind TMAIL_KV)"}</b></p>` +
          `<p>Domain Aktif (${domains.length}): <code>${domains.join(", ") || "(belum ada)"}</code></p>` +
          `</body>`,
        { status: 200, headers: { "content-type": "text/html; charset=utf-8" } }
      );
    }

    if (request.method === "GET" && path === "/api/health") {
      const domains = await listAllDomains(env);
      return jsonResp({ ok: true, service: "zcode-tmail-worker", kv_ready: Boolean(kv), domains });
    }

    if (!kv) {
      return jsonResp(
        { error: "kv_not_bound", message: "KV namespace TMAIL_KV belum di-bind di Worker." },
        503
      );
    }

    if (!checkApiKey(request, env)) {
      return jsonResp({ error: "invalid_api_key", message: "API key tidak valid." }, 401);
    }

    // --- GET /api/domains/list & /api/v1/domains ---
    if (request.method === "GET" && path === "/api/domains/list") {
      const domains = await listAllDomains(env);
      const rows = domains.map((d, i) => ({
        id: `dom_${i + 1}`,
        domain_name: d,
        is_verified: true,
        admin_approval: "approved",
      }));
      return jsonResp(rows);
    }

    if (request.method === "GET" && path === "/api/v1/domains") {
      const domains = await listAllDomains(env);
      return jsonResp({
        domains: domains.map((d, i) => ({ id: `dom_${i + 1}`, domain: d })),
      });
    }

    if (request.method === "GET" && path === "/api/domains/receives") {
      const d = normalizeDomain(url.searchParams.get("domain") || "");
      const domains = await listAllDomains(env);
      return jsonResp({ domain: d, receives: Boolean(d && domains.includes(d)) });
    }

    // --- POST /api/domains/custom/add ---
    if (request.method === "POST" && path === "/api/domains/custom/add") {
      const body = await request.json().catch(() => ({}));
      const dom = normalizeDomain(body.domainName || body.domain || "");
      if (!dom) {
        return jsonResp({ error: "invalid_domain", message: "Format domain tidak valid." }, 400);
      }
      await rememberDomain(kv, "domains:custom", dom);
      return jsonResp({ success: true, domain: dom, is_verified: true, admin_approval: "approved" });
    }

    // --- POST /api/mailbox/generate (2-fase prepare/commit identik tmailgo.com) ---
    if (request.method === "POST" && path === "/api/mailbox/generate") {
      const body = await request.json().catch(() => ({}));
      const phase = String(body.phase || "").toLowerCase();
      const allDomains = await listAllDomains(env);

      if (phase === "prepare") {
        const reqDoms = Array.isArray(body.domains)
          ? body.domains.map(normalizeDomain).filter(Boolean)
          : [];
        const pool = reqDoms.length > 0 ? reqDoms : allDomains;
        if (pool.length === 0) {
          return jsonResp({ error: "no_domains", message: "Belum ada domain aktif." }, 400);
        }
        const cap = encodeCapability(pool);
        return jsonResp({ status: "prepared", capability: cap });
      }

      let pool = allDomains;
      if (phase === "commit" && body.capability) {
        const decoded = decodeCapability(body.capability);
        if (!decoded || decoded.length === 0) {
          return jsonResp({ error: "invalid_capability", message: "Capability kedaluwarsa." }, 400);
        }
        pool = decoded;
      } else if (Array.isArray(body.domains) && body.domains.length > 0) {
        pool = body.domains.map(normalizeDomain).filter(Boolean);
      }

      if (pool.length === 0) {
        return jsonResp({ error: "no_domains", message: "Belum ada domain aktif." }, 400);
      }

      const dom = pool[randomInt(pool.length)];
      const email = `${generateLocalPart()}@${dom}`;
      const password = randomStrongPassword();
      const mb = await createOrUpsertMailbox(kv, email, password, retentionTtlSeconds(env));
      return jsonResp({ status: "complete", email: mb.email, password: mb.password, token: mb.token });
    }

    // --- POST /api/v1/mailboxes ---
    if (request.method === "POST" && path === "/api/v1/mailboxes") {
      const body = await request.json().catch(() => ({}));
      const allDomains = await listAllDomains(env);
      const reqDom = normalizeDomain(body.domain || "");
      const dom = reqDom || (allDomains.length > 0 ? allDomains[randomInt(allDomains.length)] : "");
      if (!dom) {
        return jsonResp({ error: "invalid_domain", message: "Domain tidak tersedia." }, 400);
      }
      const local = String(body.username || "").trim().toLowerCase().replace(/[^a-z0-9._-]/g, "") || generateLocalPart();
      const email = `${local}@${dom}`;
      const password = String(body.password || "").trim() || randomStrongPassword();
      const mb = await createOrUpsertMailbox(kv, email, password, retentionTtlSeconds(env));
      return jsonResp({ address: mb.email, email: mb.email, password: mb.password, token: mb.token });
    }

    // --- POST /api/auth/signup (identik tmailgo.com/login?signup=true) ---
    if (request.method === "POST" && path === "/api/auth/signup") {
      const body = await request.json().catch(() => ({}));
      const email = normalizeEmail(body.email || "");
      const password = String(body.password || "").trim();
      if (!email) {
        return jsonResp({ error: "invalid_email", message: "Format email tidak valid." }, 400);
      }
      if (password.length < 8) {
        return jsonResp({ error: "weak_password", message: "Password minimal 8 karakter." }, 400);
      }
      const dom = email.split("@")[1];
      await rememberDomain(kv, "domains:custom", dom);
      const mb = await createOrUpsertMailbox(kv, email, password, retentionTtlSeconds(env));
      return jsonResp({ success: true, email: mb.email, token: mb.token });
    }

    // --- POST /api/auth/login & POST /api/v1/token ---
    if (request.method === "POST" && (path === "/api/auth/login" || path === "/api/v1/token")) {
      const body = await request.json().catch(() => ({}));
      const email = normalizeEmail(body.email || body.address || "");
      const password = String(body.password || "").trim();
      if (!email || !password) {
        return jsonResp({ error: "invalid_credentials", message: "Email dan password wajib diisi." }, 400);
      }
      const rec = await getKvJson(kv, `mb:${email}`, null);
      if (!rec) {
        return jsonResp({ error: "invalid_credentials", message: "Mailbox tidak ditemukan." }, 401);
      }
      const hash = await sha256Hex(`${email}:${password}`);
      if (hash !== rec.password_hash) {
        return jsonResp({ error: "invalid_credentials", message: "Password salah." }, 401);
      }
      return jsonResp({ success: true, address: email, email, token: rec.token });
    }

    // --- GET /api/emails/list & /api/v1/messages ---
    if (request.method === "GET" && (path === "/api/emails/list" || path === "/api/v1/messages")) {
      const recipient = normalizeEmail(
        url.searchParams.get("recipient") || url.searchParams.get("address") || ""
      );
      if (!recipient) {
        return jsonResp({ error: "invalid_request", message: "Parameter recipient/address wajib diisi." }, 400);
      }
      const auth = await authorizeMailboxRead(request, env, recipient);
      if (!auth.ok) {
        return jsonResp({ error: "session_required", message: "Token atau password mailbox diperlukan." }, 401);
      }
      const emails = await listRecipientMessages(kv, recipient);
      const extra = auth.freshToken ? { "x-mailbox-token": auth.freshToken } : {};
      return jsonResp({ address: recipient, emails, messages: emails }, 200, extra);
    }

    // --- GET /api/emails/detail ---
    if (request.method === "GET" && path === "/api/emails/detail") {
      const recipient = normalizeEmail(url.searchParams.get("recipient") || "");
      const id = String(url.searchParams.get("id") || "").trim();
      if (!recipient || !id) {
        return jsonResp({ error: "invalid_request", message: "Parameter recipient dan id wajib diisi." }, 400);
      }
      const auth = await authorizeMailboxRead(request, env, recipient);
      if (!auth.ok) {
        return jsonResp({ error: "session_required", message: "Token mailbox tidak valid." }, 401);
      }
      const msg = await getKvJson(kv, `msg:${recipient}:${id}`, null);
      if (!msg) {
        return jsonResp({ error: "message_not_found", message: "Pesan tidak ditemukan." }, 404);
      }
      return jsonResp({ email: msg, message: msg });
    }

    // --- GET / DELETE /api/v1/messages/:id ---
    if (path.startsWith("/api/v1/messages/")) {
      const id = decodeURIComponent(path.slice("/api/v1/messages/".length));
      const recipient = normalizeEmail(
        url.searchParams.get("address") || url.searchParams.get("recipient") || ""
      );
      if (!recipient || !id) {
        return jsonResp({ error: "invalid_request", message: "Parameter address dan id wajib diisi." }, 400);
      }
      const auth = await authorizeMailboxRead(request, env, recipient);
      if (!auth.ok) {
        return jsonResp({ error: "session_required", message: "Token mailbox tidak valid." }, 401);
      }
      if (request.method === "DELETE") {
        await kv.delete(`msg:${recipient}:${id}`);
        return jsonResp({ deleted: true, id });
      }
      const msg = await getKvJson(kv, `msg:${recipient}:${id}`, null);
      if (!msg) {
        return jsonResp({ error: "message_not_found", message: "Pesan tidak ditemukan." }, 404);
      }
      return jsonResp({ message: msg, email: msg });
    }

    return jsonResp({ error: "not_found", message: "Endpoint tidak ditemukan." }, 404);
  },
};
