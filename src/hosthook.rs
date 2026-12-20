// hosthook.rs — failover permintaan di dalam proses host (app-server).
//
// Temuan REA: request model dieksekusi proses HOST (app-server, Electron
// sebagai Node); error kuota membawa signature eksplisit di chunk pertama
// stream SSE; runtime tidak me-retry (retryable:false).
//
// Mekanisme: tool menulis zr-hook.cjs ke folder data, dan meluncurkan ZCode
// dengan NODE_OPTIONS="--require <zr-hook.cjs> --inspect=0" sehingga hook
// HIDUP DI DALAM proses host sejak boot: response provider yang membawa
// error kuota DITAHAN, Authorization diganti token akun sehat cadangan
// (dibaca dari spare-token.txt yang disegarkan watcher), request yang SAMA
// diulang, response baru dilepaskan ke runtime — turn tidak pernah melihat
// error. Tanpa inspector, tanpa restart per switch.
use crate::cfg;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpareItem {
    pub name: String,
    pub token: String,
    pub percent: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HookSwapped {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub token: String,
    #[serde(default, rename = "fromToken")]
    pub from_token: String,
    #[serde(default)]
    pub at: u64,
    #[serde(default)]
    pub pid: u32,
}

pub fn hook_path() -> PathBuf {
    cfg::store_dir().join("zr-hook.cjs")
}

pub fn token_path() -> PathBuf {
    cfg::store_dir().join("spare-token.txt")
}

pub fn spare_pool_path() -> PathBuf {
    cfg::store_dir().join("spare-pool.json")
}

pub fn active_token_path() -> PathBuf {
    cfg::store_dir().join("active-token.json")
}

pub fn hook_swapped_path() -> PathBuf {
    cfg::store_dir().join("hook-swapped.json")
}

/// Sumber hook v6 (CommonJS, mandiri). Menangani:
/// 1) Pre-swap 0ms dari `active-token.json` HANYA selama jendela 120 dtk pasca
///    switch (saat host mungkin masih memakai kredensial lama) atau bila token
///    request sudah ditandai habis;
/// 2) In-flight retry 0ms saat respons JSON maupun SSE mengembalikan error kuota
///    (1005 dll.) ATAU 401/403 — request yang SAMA diulang dengan token sehat;
/// 3) Header Authorization dibangun lewat objek `Headers` (case-insensitive) —
///    v3/v4 menghasilkan dua key `authorization` + `Authorization` pada objek
///    biasa sehingga Undici mengirim `Bearer x, Bearer x` dan server membalas
///    401 "Provider authentication failed" setiap kali hook mengganti token;
/// 4) v6: sanitasi payload Anthropic sebelum dikirim — memindahkan blok `image`
///    di dalam `tool_result.content[]` menjadi sibling block di pesan `user` yang
///    sama agar gateway Z.ai/GLM tidak menolak dengan error parameter `[1210]`,
///    serta menghapus `1210` dari `__QUOTA_RE` agar akun sehat tidak salah
///    ditandai habis kuota.
/// 5) v7: hanya mencegat host resmi ZCode/Z.ai (`*.z.ai`, `*.bigmodel.cn`) —
///    TIDAK pernah membajak atau mengganti API key milik provider kustom maupun
///    endpoint lokal (`127.0.0.1`, `localhost`, 9Router, ZCode Rotator Gateway, dll.).
pub const HOOK_VERSION: u32 = 7;
pub const HOOK_CJS: &str = r#"// zr-hook.cjs v7 - in-flight zero-interruption failover + proactive token override + tool_result image hoist + z.ai host guard (ZCode Rotator)
try {
  if ((Number(globalThis.__zrHookVersion) || 0) >= 7) return;
  if (Array.isArray(process.argv) && (process.argv.includes('--prepare-storage') || process.argv.includes('--version'))) return;

  const __req = typeof require === 'function' ? require
    : (typeof process.getBuiltinModule === 'function' ? ((m) => process.getBuiltinModule(m))
    : (process.mainModule && typeof process.mainModule.require === 'function' ? process.mainModule.require.bind(process.mainModule) : null));
  if (!__req) return;

  globalThis.__zrHookInstalled = true;
  globalThis.__zrHookVersion = 7;

  const __fs = __req('fs');
  const __path = __req('path');
  const __baseDir = process.env.ZR_DATA_DIR || (typeof __dirname === 'string' && __dirname ? __dirname : __path.join(process.env.USERPROFILE || process.env.HOME || '', '.zcode-rotator'));
  const __tokenFile = __path.join(__baseDir, 'spare-token.txt');
  const __poolFile = __path.join(__baseDir, 'spare-pool.json');
  const __activeFile = __path.join(__baseDir, 'active-token.json');
  const __swappedFile = __path.join(__baseDir, 'hook-swapped.json');
  const __orig = globalThis.__zrOrigFetch || globalThis.fetch;
  globalThis.__zrOrigFetch = __orig;
  const __PRESWAP_WINDOW_MS = 120000;

  // Paksa AiSdkModelExecution.providerTransports (Map) membangun ulang transport
  // agar proses app-server yang sudah terlanjur hidup ikut memakai globalThis.fetch baru.
  if (!globalThis.__zrMapHooked) {
    globalThis.__zrMapHooked = true;
    const __origMapGet = Map.prototype.get;
    Map.prototype.get = function (k) {
      const v = __origMapGet.call(this, k);
      if (typeof k === 'string' && typeof v === 'function' && this.__zrVer !== globalThis.__zrHookVersion) {
        try {
          const s = Function.prototype.toString.call(v);
          if (s.includes('lWs(') || s.includes('dWs(') || s.includes('uWs(')) {
            this.__zrVer = globalThis.__zrHookVersion;
            this.clear();
            return undefined;
          }
        } catch (e) {}
      }
      return v;
    };
  }

  // v5/v6: daftar "habis" dibuat BARU agar tanda palsu versi lama (header ganda / 1210) dibersihkan.
  const __exhausted = new Map(); // token -> kedaluwarsa (epoch ms)
  globalThis.__zrExhausted = __exhausted;
  let __activeOverride = null;
  globalThis.__zrActiveOverride = null;
  globalThis.__zrHook = { hits: 0, swaps: 0, preSwaps: 0, reqs: 0, imgHoists: 0, err: '', lastReason: '', lastStatus: 0, version: 6 };

  function __isExhausted(tok) {
    if (!tok) return false;
    const until = __exhausted.get(tok);
    if (!until) return false;
    if (Date.now() > until) { __exhausted.delete(tok); return false; }
    return true;
  }
  function __markExhausted(tok, ttl) {
    if (tok) __exhausted.set(tok, Date.now() + ttl);
  }

  function __syncActiveFromDisk() {
    try {
      const obj = JSON.parse(__fs.readFileSync(__activeFile, 'utf8'));
      const tok = obj && typeof obj.token === 'string' ? obj.token.trim() : '';
      const at = Number((obj && obj.at) || 0);
      if (tok && !__isExhausted(tok)) {
        if (!__activeOverride || at > (__activeOverride.at || 0) || __isExhausted(__activeOverride.token)) {
          __activeOverride = { name: String(obj.name || ''), token: tok, at: at || Date.now() };
          globalThis.__zrActiveOverride = __activeOverride;
        }
      }
    } catch (e) {}
  }

  function __writeJsonAtomic(file, obj) {
    try {
      const tmp = file + '.tmp.' + process.pid;
      __fs.writeFileSync(tmp, JSON.stringify(obj));
      __fs.renameSync(tmp, file);
    } catch (e) {}
  }

  function __readCandidates(exclude) {
    const out = [];
    const seen = new Set((exclude || []).filter(Boolean));
    const push = (name, tok, pct) => {
      if (tok && !seen.has(tok) && !__isExhausted(tok)) {
        seen.add(tok);
        out.push({ name: String(name || ''), token: tok, percent: Number(pct || 100) });
      }
    };
    try {
      const arr = JSON.parse(__fs.readFileSync(__poolFile, 'utf8'));
      if (Array.isArray(arr)) {
        for (const it of arr) push(it && it.name, it && typeof it.token === 'string' ? it.token.trim() : '', it && it.percent);
      }
    } catch (e) {}
    try { push('', __fs.readFileSync(__tokenFile, 'utf8').trim(), 100); } catch (e) {}
    if (typeof globalThis.__zrSpareToken === 'string') push('', globalThis.__zrSpareToken.trim(), 100);
    return out;
  }

  function __headersOf(input, init) {
    try {
      return new Headers((init && init.headers) || (input && typeof input === 'object' && input.headers) || undefined);
    } catch (e) {
      return new Headers();
    }
  }

  function __extractToken(input, init) {
    const h = __headersOf(input, init);
    const auth = (h.get('authorization') || '').trim();
    const m = /^Bearer\s+(.+)$/i.exec(auth);
    if (m && m[1]) return m[1].trim();
    return (h.get('x-api-key') || '').trim();
  }

  // Bangun ulang request dengan token lain. Header disimpan sebagai objek
  // Headers (case-insensitive) sehingga TIDAK PERNAH ada Authorization ganda.
  function __withToken(input, init, srcReq, token) {
    const h = __headersOf(srcReq || input, init);
    const hadAuth = h.has('authorization');
    const hadKey = h.has('x-api-key');
    h.delete('authorization');
    h.delete('x-api-key');
    h.delete('content-length');
    if (hadAuth || !hadKey) h.set('authorization', 'Bearer ' + token);
    if (hadKey) h.set('x-api-key', token);
    if (srcReq) {
      const r = new Request(srcReq.clone(), { headers: h });
      return [r, init ? Object.assign({}, init, { headers: h }) : undefined];
    }
    const url = typeof input === 'string' ? input : (input && (input.href || input.url)) || input;
    return [url, Object.assign({}, init || {}, { headers: h })];
  }

  const __QUOTA_RE = /exceed quota limit|quota has been used up|insufficient_quota|quota.*exhausted|request has been blocked due to unusual activity|coding_plan_security_verification_required|"code"\s*:\s*"?(?:1005|1113|1302|1303|1304|1308|1309|3012)"?/i;

  function __classify(status, text) {
    if (status === 401 || status === 403) return 'auth';
    if (text && __QUOTA_RE.test(text)) return 'quota';
    return '';
  }

  async function __inspect(resp) {
    const ct = (resp.headers && resp.headers.get && resp.headers.get('content-type')) || '';
    if (resp.status === 200 && /text\/event-stream/i.test(ct) && resp.body && typeof resp.body.getReader === 'function') {
      const reader = resp.body.getReader();
      const chunks = [];
      const dec = new TextDecoder();
      let teks = '';
      let done = false;
      while (!done && teks.length < 2048) {
        const r = await reader.read();
        if (r.value && r.value.byteLength > 0) {
          chunks.push(r.value);
          teks += dec.decode(r.value, { stream: true });
        }
        if (r.done) { done = true; break; }
        if (__classify(resp.status, teks)) break;
        if (/data\s*:/i.test(teks) && /\r?\n\r?\n/.test(teks)) break;
      }
      const hClean = new Headers(resp.headers);
      hClean.delete('content-length');
      hClean.delete('content-encoding');
      const kind = __classify(resp.status, teks);
      if (kind) {
        try { await reader.cancel(); } catch (e) {}
        return {
          bad: true, kind, status: resp.status, reason: teks.slice(0, 240),
          resp: new Response(teks, { status: resp.status, statusText: resp.statusText, headers: hClean }),
        };
      }
      const sisa = new ReadableStream({
        start(c) {
          for (const ch of chunks) c.enqueue(ch);
          if (done) c.close();
        },
        async pull(c) {
          try {
            const r = await reader.read();
            if (r.done) c.close();
            else c.enqueue(r.value);
          } catch (e) { c.error(e); }
        },
        cancel(why) { try { reader.cancel(why); } catch (e) {} },
      });
      return { bad: false, resp: new Response(sisa, { status: resp.status, statusText: resp.statusText, headers: hClean }) };
    }

    const cl = Number((resp.headers && resp.headers.get && resp.headers.get('content-length')) || -1);
    if (resp.status !== 200 || /json|text\/plain/i.test(ct) || (cl >= 0 && cl <= 64000)) {
      let teks = '';
      try { teks = await resp.clone().text(); } catch (e) {}
      const kind = __classify(resp.status, teks);
      if (kind) return { bad: true, kind, status: resp.status, reason: teks.slice(0, 240), resp };
    }
    return { bad: false, resp };
  }

  function __notifySwapped(cand, fromToken, reason) {
    __writeJsonAtomic(__swappedFile, {
      name: cand.name || '', token: cand.token, fromToken: fromToken || '',
      reason: reason || '', at: Date.now(), pid: process.pid,
    });
  }

  // v6: Z.ai/GLM gateway menolak blok {type:"image"} di dalam tool_result.content[]
  // dengan error [1210] (API parameter error), padahal image top-level di pesan user
  // diterima normal. Pindahkan image keluar dari tool_result menjadi sibling block
  // di pesan user yang sama (tepat setelah blok tool_result terakhir) tanpa mengubah
  // urutan tool_result maupun jumlah breakpoint cache_control.
  function __sanitizeToolResultImages(bodyStr) {
    if (typeof bodyStr !== 'string' || !bodyStr.includes('"tool_result"') || !bodyStr.includes('"image"')) {
      return null;
    }
    let obj;
    try { obj = JSON.parse(bodyStr); } catch (e) { return null; }
    if (!obj || !Array.isArray(obj.messages)) return null;
    let changed = false;
    for (let i = 0; i < obj.messages.length; i++) {
      const m = obj.messages[i];
      if (!m || m.role !== 'user' || !Array.isArray(m.content)) continue;
      let lastTr = -1;
      const hoisted = [];
      for (let j = 0; j < m.content.length; j++) {
        const blk = m.content[j];
        if (!blk || blk.type !== 'tool_result') continue;
        lastTr = j;
        if (!Array.isArray(blk.content)) continue;
        const imgs = [];
        const kept = [];
        for (let k = 0; k < blk.content.length; k++) {
          const sub = blk.content[k];
          if (sub && sub.type === 'image') {
            const cleanImg = Object.assign({}, sub);
            if ('cache_control' in cleanImg) delete cleanImg.cache_control;
            imgs.push(cleanImg);
          } else {
            kept.push(sub);
          }
        }
        if (imgs.length === 0) continue;
        changed = true;
        if (kept.length === 0) {
          blk.content = '[Image returned by tool; attached below in user message]';
        } else if (kept.every((x) => x && x.type === 'text' && typeof x.text === 'string')) {
          const txt = kept.map((x) => x.text).join('\n');
          blk.content = txt || '[Image returned by tool; attached below in user message]';
        } else {
          blk.content = kept;
        }
        const label = blk.tool_use_id ? ('[Image from tool_result ' + blk.tool_use_id + ']') : '[Image from tool_result]';
        hoisted.push({ type: 'text', text: label });
        for (let k = 0; k < imgs.length; k++) hoisted.push(imgs[k]);
      }
      if (hoisted.length > 0 && lastTr >= 0) {
        const out = [];
        for (let j = 0; j < m.content.length; j++) {
          out.push(m.content[j]);
          if (j === lastTr) {
            for (let k = 0; k < hoisted.length; k++) out.push(hoisted[k]);
          }
        }
        m.content = out;
      }
    }
    return changed ? JSON.stringify(obj) : null;
  }

  async function __sanitizeRequest(input, init, srcReq) {
    try {
      if (init && typeof init.body === 'string') {
        const fixed = __sanitizeToolResultImages(init.body);
        if (fixed !== null) {
          const h = __headersOf(srcReq || input, init);
          h.delete('content-length');
          return { input, init: Object.assign({}, init, { body: fixed, headers: h }), srcReq, changed: true };
        }
        return { input, init, srcReq, changed: false };
      }
      if (init && init.body && (init.body instanceof ArrayBuffer || ArrayBuffer.isView(init.body))) {
        const raw = new TextDecoder().decode(init.body);
        const fixed = __sanitizeToolResultImages(raw);
        if (fixed !== null) {
          const h = __headersOf(srcReq || input, init);
          h.delete('content-length');
          return { input, init: Object.assign({}, init, { body: fixed, headers: h }), srcReq, changed: true };
        }
        return { input, init, srcReq, changed: false };
      }
      if (srcReq && !(init && init.body != null)) {
        const mth = String((init && init.method) || srcReq.method || 'GET').toUpperCase();
        if (mth === 'POST') {
          const raw = await srcReq.clone().text();
          const fixed = __sanitizeToolResultImages(raw);
          if (fixed !== null) {
            const h = __headersOf(srcReq, init);
            h.delete('content-length');
            const rInit = Object.assign({}, init || {}, { method: mth, headers: h, body: fixed });
            if (!rInit.signal && srcReq.signal) rInit.signal = srcReq.signal;
            const newReq = new Request(srcReq.url, rInit);
            return { input: newReq.clone(), init: undefined, srcReq: newReq, changed: true };
          }
        }
      }
    } catch (e) {}
    return { input, init, srcReq, changed: false };
  }

  const __MODEL_URL_RE = /\/anthropic\/|\/v1\/messages|\/chat\/completions/i;
  const __ZAI_HOST_RE = /(?:^|\.)(?:z\.ai|bigmodel\.cn)$/i;
  function __isZaiUrl(u) {
    try {
      const h = new URL(u).hostname.toLowerCase();
      return __ZAI_HOST_RE.test(h);
    } catch (e) { return false; }
  }

  globalThis.fetch = async function (input, init) {
    let url = '';
    try { url = typeof input === 'string' ? input : (input && (input.href || input.url)) || String(input || ''); } catch (e) {}
    if (!__MODEL_URL_RE.test(url) || !__isZaiUrl(url)) return __orig.call(globalThis, input, init);

    const H = globalThis.__zrHook;
    H.reqs++;
    const rawSrcReq = (typeof Request !== 'undefined' && input instanceof Request) ? input.clone() : null;
    const san = await __sanitizeRequest(input, init, rawSrcReq);
    if (san.changed) H.imgHoists++;
    const baseInput = san.input;
    const baseInit = san.init;
    const srcReq = san.srcReq;
    const origTok = __extractToken(baseInput, baseInit);
    let curInput = baseInput;
    let curInit = baseInit;
    let reqTok = origTok;

    // 1) Pre-swap proaktif (jendela 120 dtk pasca switch, atau token request sudah habis)
    __syncActiveFromDisk();
    const ov = __activeOverride;
    if (origTok && ov && ov.token && ov.token !== origTok && !__isExhausted(ov.token)
        && (Date.now() - (ov.at || 0) < __PRESWAP_WINDOW_MS || __isExhausted(origTok))) {
      const p = __withToken(baseInput, baseInit, srcReq, ov.token);
      curInput = p[0]; curInit = p[1]; reqTok = ov.token;
      H.preSwaps++;
    } else if (origTok && __isExhausted(origTok)) {
      const c0 = __readCandidates([origTok]);
      if (c0.length > 0) {
        __activeOverride = { name: c0[0].name, token: c0[0].token, at: Date.now() };
        globalThis.__zrActiveOverride = __activeOverride;
        const p = __withToken(baseInput, baseInit, srcReq, c0[0].token);
        curInput = p[0]; curInit = p[1]; reqTok = c0[0].token;
        H.preSwaps++;
      }
    }

    const resp = await __orig.call(globalThis, curInput, curInit);
    let hasil;
    try { hasil = await __inspect(resp); } catch (e) { H.err = String(e); return resp; }
    if (!hasil.bad) return hasil.resp;

    // 2) In-flight retry 0ms: tahan respons gagal, ulangi request yang SAMA dengan token sehat
    try {
      H.hits++;
      H.lastReason = String(hasil.reason || '').slice(0, 160);
      H.lastStatus = hasil.status || 0;
      __markExhausted(reqTok, hasil.kind === 'quota' ? 30 * 60000 : 5 * 60000);
      if (__activeOverride && __activeOverride.token === reqTok) {
        __activeOverride = null;
        globalThis.__zrActiveOverride = null;
      }
      const cands = __readCandidates([reqTok]);
      if (origTok && origTok !== reqTok && !__isExhausted(origTok) && !cands.some((c) => c.token === origTok)) {
        cands.push({ name: '', token: origTok, percent: 0, orig: true });
      }
      const batas = Math.min(cands.length, 6);
      for (let i = 0; i < batas; i++) {
        const cand = cands[i];
        const p = __withToken(baseInput, baseInit, srcReq, cand.token);
        let r2;
        try { r2 = await __orig.call(globalThis, p[0], p[1]); } catch (e) { H.err = String(e); continue; }
        let h2;
        try { h2 = await __inspect(r2); } catch (e) { H.err = String(e); continue; }
        if (!h2.bad) {
          H.swaps++;
          if (!cand.orig) {
            __activeOverride = { name: cand.name, token: cand.token, at: Date.now() };
            globalThis.__zrActiveOverride = __activeOverride;
            __writeJsonAtomic(__activeFile, { name: cand.name || '', token: cand.token, at: Date.now(), pid: process.pid });
            __notifySwapped(cand, reqTok, hasil.reason || '');
          }
          return h2.resp;
        }
        __markExhausted(cand.token, h2.kind === 'quota' ? 30 * 60000 : 5 * 60000);
      }
    } catch (e) {
      try { H.err = String(e); } catch (e2) {}
    }
    return hasil.resp || resp;
  };

  try {
    if (!Array.isArray(process.argv) || process.argv.includes('app-server') || !process.argv.length) {
      __fs.mkdirSync(__baseDir, { recursive: true });
      __fs.writeFileSync(__path.join(__baseDir, 'hook-alive-' + process.pid + '.flag'), 'v7:' + String(Date.now()));
    }
  } catch (e) {}
} catch (e) {
  try { globalThis.__zrHookInstallError = String(e); } catch (e2) {}
}"#;

fn patch_zcode_cjs_text(isi: &str, hook_fallback: &str) -> Option<String> {
    let target_bind = "let t=e.fetch??globalThis.fetch.bind(globalThis);";
    let ganti_bind = "let t=e.fetch??((...r)=>globalThis.fetch(...r));";
    let butuh_patch_bind = isi.contains(target_bind);

    let fallback_norm = hook_fallback.replace('\\', "/");
    let fallback_json = serde_json::to_string(&fallback_norm).ok()?;
    let suntikan = format!(
        "\"use strict\";try{{require(process.env.ZR_HOOK||{})}}catch(e){{}};",
        fallback_json
    );

    let mut baru = isi.to_string();
    let head_len = baru.len().min(600);
    let sudah_require = baru[..head_len].contains("zr-hook.cjs");
    if let Some(us_pos) = baru[..head_len].find("\"use strict\";") {
        let after_us = us_pos + "\"use strict\";".len();
        let rest_end = baru.len().min(after_us + 500);
        let rest = &baru[after_us..rest_end];
        if rest.starts_with("try{require(") {
            if let Some(end_rel) = rest.find("}catch(e){};") {
                let end_abs = after_us + end_rel + "}catch(e){};".len();
                let existing = &baru[us_pos..end_abs];
                if existing.contains("zr-hook.cjs") && existing != suntikan {
                    baru.replace_range(us_pos..end_abs, &suntikan);
                }
            }
        } else if !sudah_require {
            baru.replace_range(us_pos..after_us, &suntikan);
        }
    } else if !sudah_require {
        return None;
    }

    if butuh_patch_bind {
        baru = baru.replacen(target_bind, ganti_bind, 1);
    }
    Some(baru)
}

/// Pasang pemanggil `zr-hook.cjs` secara idempoten ke `resources/glm/zcode.cjs`
/// serta pastikan `Ppt(e)` memanggil `globalThis.fetch` secara dinamis.
pub fn pasang_ke_zcode_cjs() -> bool {
    if cfg!(test) {
        return true;
    }
    let raw_exe = PathBuf::from(crate::zproc::resolve_zcode_exe());
    // Resolusi symlink (di Linux /usr/bin/zcode sering berupa symlink ke /opt/ZCode/zcode)
    let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    let mut cands: Vec<PathBuf> = Vec::new();
    if let Some(induk) = exe.parent() {
        cands.push(induk.join("resources").join("glm").join("zcode.cjs"));
        if let Some(kakek) = induk.parent() {
            cands.push(kakek.join("lib").join("zcode").join("resources").join("glm").join("zcode.cjs"));
            cands.push(kakek.join("share").join("zcode").join("resources").join("glm").join("zcode.cjs"));
        }
    }
    let Some(cjs) = cands.into_iter().find(|p| p.exists()) else {
        return false;
    };
    let Ok(isi) = std::fs::read_to_string(&cjs) else {
        return false;
    };
    let hook_fallback = hook_path().to_string_lossy().to_string();
    let Some(baru) = patch_zcode_cjs_text(&isi, &hook_fallback) else {
        return false;
    };
    if baru == isi {
        return true;
    }
    if crate::store::atomic_write(&cjs, &baru).is_ok() {
        crate::logging::log_info_quiet(&format!(
            "hosthook: zr-hook.cjs v{} + dynamic fetch berhasil dipasang ke resources/glm/zcode.cjs",
            HOOK_VERSION
        ));
        return true;
    }
    false
}

/// Tulis/perbarui zr-hook.cjs di folder data & pasang ke zcode.cjs (dipanggil saat startup tool).
pub fn pastikan_file() {
    crate::logging::ensure_dirs();
    let p = hook_path();
    let perlu = match std::fs::read_to_string(&p) {
        Ok(lama) => lama != HOOK_CJS,
        Err(_) => true,
    };
    if perlu {
        let _ = crate::store::atomic_write(&p, HOOK_CJS);
    }
    let _ = pasang_ke_zcode_cjs();
}

/// Nilai NODE_OPTIONS untuk launcher ZCode (kosong bila failover mati).
pub fn node_options() -> String {
    if !cfg::cfg().hot_switch {
        return String::new();
    }
    pastikan_file();
    let raw = hook_path().to_string_lossy().to_string();
    let formatted = if cfg!(windows) {
        // Node.js memperlakukan '\' sebagai escape di dalam "..." pada NODE_OPTIONS
        raw.replace('\\', "/")
    } else {
        raw.replace('\\', "\\\\").replace('"', "\\\"")
    };
    if formatted.contains(char::is_whitespace) || formatted.contains('"') {
        format!("--require \"{}\" --inspect=0", formatted)
    } else {
        format!("--require {} --inspect=0", formatted)
    }
}

/// Simpan token cadangan tunggal untuk kompatibilitas mundur.
#[allow(dead_code)]
pub fn tulis_spare_token(token: &str) {
    crate::logging::ensure_dirs();
    let _ = crate::store::atomic_write(&token_path(), token);
}

/// Simpan daftar kolam akun siaga (spare-pool.json) + perbarui spare-token.txt.
pub fn tulis_spare_pool(pool: &[SpareItem]) {
    crate::logging::ensure_dirs();
    if let Some(pertama) = pool.first() {
        let _ = crate::store::atomic_write(&token_path(), &pertama.token);
    } else {
        let _ = crate::store::atomic_write(&token_path(), "");
    }
    if let Ok(json) = serde_json::to_string_pretty(pool) {
        let _ = crate::store::atomic_write(&spare_pool_path(), &json);
    }
}

/// Simpan token akun yang sedang aktif sekarang (`active-token.json`) agar
/// `zr-hook.cjs` v3 langsung meng-override token request berikutnya dalam 0ms
/// bahkan sebelum Electron Main Process sempat memuat ulang `credentials.json`.
pub fn tulis_active_token(name: &str, token: &str) {
    let tok = token.trim();
    if tok.is_empty() {
        return;
    }
    crate::logging::ensure_dirs();
    let payload = serde_json::json!({
        "name": name,
        "token": tok,
        "at": crate::logging::now_ms(),
        "pid": std::process::id(),
    });
    if let Ok(s) = serde_json::to_string(&payload) {
        let _ = crate::store::atomic_write(&active_token_path(), &s);
    }
}

/// Ambil dan konsumsi sinyal bahwa zr-hook.cjs baru saja mengganti akun di tengah request.
pub fn ambil_hook_swapped() -> Option<HookSwapped> {
    let p = hook_swapped_path();
    if !p.exists() {
        return None;
    }
    let isi = std::fs::read_to_string(&p).ok()?;
    let _ = std::fs::remove_file(&p);
    let parsed: HookSwapped = serde_json::from_str(&isi).ok()?;
    if parsed.token.trim().is_empty() {
        return None;
    }
    Some(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_options_aman_untuk_spasi_dan_format_valid() {
        let opts = node_options();
        if cfg::cfg().hot_switch {
            assert!(opts.starts_with("--require "));
            assert!(opts.ends_with(" --inspect=0"));
            assert!(opts.contains("zr-hook.cjs"));
            if hook_path().to_string_lossy().contains(' ') {
                assert!(opts.contains('"'), "path ber-spasi harus dikutip di NODE_OPTIONS: {}", opts);
            }
        }
    }

    #[test]
    fn hook_v7_konsisten_dan_bebas_false_positive_1210() {
        assert_eq!(HOOK_VERSION, 7);
        assert!(HOOK_CJS.contains("globalThis.__zrHookVersion = 7;"));
        assert!(HOOK_CJS.contains("'v7:' + String(Date.now())"));
        assert!(HOOK_CJS.contains("function __isZaiUrl(u)"));
        assert!(HOOK_CJS.contains("!__isZaiUrl(url)"));
        assert!(HOOK_CJS.contains("function __sanitizeToolResultImages"));
        assert!(HOOK_CJS.contains("imgHoists: 0"));
        let quota_line = HOOK_CJS
            .lines()
            .find(|l| l.contains("const __QUOTA_RE ="))
            .expect("__QUOTA_RE harus ada");
        assert!(
            !quota_line.contains("1210"),
            "1210 (invalid_request_error) tidak boleh dianggap error kuota: {}",
            quota_line
        );
        assert!(quota_line.contains("1005"));
        assert!(quota_line.contains("1113"));
        assert!(quota_line.contains("3012"));
    }

    #[test]
    fn patch_zcode_cjs_memasang_fallback_path_lokal_untuk_buka_manual() {
        let hook = r"C:\Users\agung\Desktop\ZCode Rotator\data\zr-hook.cjs";
        let fresh = "#!/usr/bin/env node\n\"use strict\";var x=1;let t=e.fetch??globalThis.fetch.bind(globalThis);";
        let patched = patch_zcode_cjs_text(fresh, hook).expect("patch fresh harus berhasil");
        assert!(patched.contains(r#"process.env.ZR_HOOK||"C:/Users/agung/Desktop/ZCode Rotator/data/zr-hook.cjs""#));
        assert!(patched.contains("let t=e.fetch??((...r)=>globalThis.fetch(...r));"));
        // Idempoten
        assert_eq!(patch_zcode_cjs_text(&patched, hook).unwrap(), patched);

        // Migrasi dari suntikan lama berbasis USERPROFILE/.zcode-rotator
        let legacy = "#!/usr/bin/env node\n\"use strict\";try{require(process.env.ZR_HOOK||((process.env.USERPROFILE||process.env.HOME||\"\")+\"/.zcode-rotator/zr-hook.cjs\"))}catch(e){};var x=1;";
        let migrated = patch_zcode_cjs_text(legacy, hook).expect("migrasi harus berhasil");
        assert!(migrated.contains(r#"process.env.ZR_HOOK||"C:/Users/agung/Desktop/ZCode Rotator/data/zr-hook.cjs""#));
        assert!(!migrated.contains(".zcode-rotator/zr-hook.cjs"));
    }
}
