// device.rs — identitas "device baru" per akun.
//
// Masalah: sign up lewat jendela CDP memakai browser asli bawaan PC, jadi
// walau IP/proxy berbeda, sidik jari device-nya selalu sama (UA, GPU, canvas,
// WebGL, audio, resolusi, core, RAM, bahasa). Akun pertama lolos, akun kedua
// dan seterusnya sering ditolak server karena dianggap device yang sama.
//
// Solusi: tiap akun dapat DeviceProfile acak yang kohiren — flag Chrome
// (--user-agent/--lang/--window-size) + skrip spoofing yang disuntik lewat CDP
// SEBELUM skrip halaman berjalan (Page.addScriptToEvaluateOnNewDocument) +
// header HTTP konsisten untuk panggilan API chat.z.ai. Profil disimpan di
// meta.json akun sehingga klaim/referral akun itu selalu tampil sebagai device
// yang sama (konsisten per akun, beda antar akun). Timezone TIDAK diubah agar
// tetap cocok dengan lokasi IP/proxy.
use crate::crypt;
use crate::store;
use rand::Rng;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

// FONT CLOAKING: daftar font asli adalah sidik jari mesin paling stabil yang
// tersisa (diukur lewat elemen offscreen/tersembunyi). Ukurannya diturunkan
// dari (seed, font, teks) — konsisten per device, beda antar device. Elemen
// yang TERLIHAT (termasuk captcha) tidak disentuh. Matikan dengan env
// ZR_NO_FONT_SPOOF=1 untuk A/B test.
const FONT_CLOAK_BLOCK: &str = r#"try {
    function hstr(s){var h=2166136261;for(var i=0;i<s.length;i++){h^=s.charCodeAt(i);h=Math.imul(h,16777619);}return h>>>0;}
    var CORE = ['arial','helvetica','times new roman','courier new','georgia','verdana','trebuchet ms','consolas','segoe ui','monospace','sans-serif','serif','system-ui'];
    try {
      if (document.fonts && document.fonts.check){
        var origCheck = document.fonts.check.bind(document.fonts);
        document.fonts.check = function(font){
          try {
            var f = String(font || '').toLowerCase();
            for (var i=0;i<CORE.length;i++){ if (f.indexOf(CORE[i]) !== -1) return true; }
            return (hstr('__SEED__' + f) % 100) < 62;
          } catch(e){ return origCheck.apply(document.fonts, arguments); }
        };
      }
    } catch(e) {}
    var dOW = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetWidth');
    var dOH = Object.getOwnPropertyDescriptor(HTMLElement.prototype, 'offsetHeight');
    var oRect = Element.prototype.getBoundingClientRect;
    function fakeDims(el){
      var fam = '', txt = '';
      try { fam = (getComputedStyle(el).fontFamily || ''); } catch(e){}
      try { txt = (el.textContent || '').slice(0, 80); } catch(e){}
      var h1 = hstr('__SEED__|' + fam + '|' + txt);
      var w = 6 + (h1 % 46) + Math.min(txt.length, 60) * (4 + (h1 % 3));
      var h = 12 + ((h1 >>> 8) % 12);
      return [w, h];
    }
    function isProbe(el){
      try {
        if (!el || el.nodeType !== 1) return false;
        var st;
        try { st = getComputedStyle(el); } catch(e){ return false; }
        if (st.display === 'none' || st.visibility === 'hidden' || st.opacity === '0') return true;
        var r = oRect.call(el);
        if (r.width === 0 && r.height === 0) return false;
        var vw = window.innerWidth || 9999, vh = window.innerHeight || 9999;
        if (r.right <= 0 || r.bottom <= 0 || r.left >= vw || r.top >= vh) return true;
        return false;
      } catch(e){ return false; }
    }
    try {
      if (dOW && dOW.get){ Object.defineProperty(HTMLElement.prototype, 'offsetWidth', { get: function(){ if (isProbe(this)){ return fakeDims(this)[0]; } return dOW.get.call(this); }, configurable: true }); }
      if (dOH && dOH.get){ Object.defineProperty(HTMLElement.prototype, 'offsetHeight', { get: function(){ if (isProbe(this)){ return fakeDims(this)[1]; } return dOH.get.call(this); }, configurable: true }); }
      Element.prototype.getBoundingClientRect = function(){
        var r = oRect.apply(this, arguments);
        if (isProbe(this)){
          var f = fakeDims(this);
          try { return new DOMRect(r.left, r.top, f[0], f[1]); } catch(e){ return r; }
        }
        return r;
      };
    } catch(e) {}
  } catch(e) {}"#;

#[derive(Clone)]
pub struct DeviceProfile {    pub seed: String,           // sumber noise canvas/audio (stabil per device)
    pub major: u32,             // versi utama Chrome
    pub build: u32,
    pub patch: u32,
    pub platform_ver: String,   // platformVersion UA-CH ("10.0.0" = Win10, "15.0.0" = Win11)
    pub notabrand: (String, String), // merek "Not A Brand" yang diacak Chrome
    pub langs: Vec<String>,
    pub screen_w: u32,
    pub screen_h: u32,
    pub dpr: f64,
    pub taskbar: u32,           // selisih availHeight (40-48)
    pub cores: u32,
    pub mem: u32,               // navigator.deviceMemory (Chrome maks 8)
    pub gpu_name: String,       // tampilan pendek untuk log
    pub gpu_vendor: String,     // UNMASKED_VENDOR_WEBGL
    pub gpu_renderer: String,   // UNMASKED_RENDERER_WEBGL
    pub win_w: u32,
    pub win_h: u32,
    pub device_mid: String,     // X-Device-Mid billing/claim — khusus akun ini
}

const CHROME_VERSIONS: &[(u32, u32)] = &[
    (148, 7612), (149, 7660), (150, 7711), (151, 7762), (152, 7815),
    (153, 7864), (154, 7912), (155, 7963), (156, 8010), (157, 8058),
    (158, 8106), (159, 8154),
];

const GPUS: &[(&str, &str, &str)] = &[
    ("Intel UHD 620", "Google Inc. (Intel)", "ANGLE (Intel, Intel(R) UHD Graphics 620 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("Intel Iris Xe", "Google Inc. (Intel)", "ANGLE (Intel, Intel(R) Iris(R) Xe Graphics Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("Intel UHD 730", "Google Inc. (Intel)", "ANGLE (Intel, Intel(R) UHD Graphics 730 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("GTX 1650", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce GTX 1650 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RTX 3050", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce RTX 3050 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RTX 3060", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce RTX 3060 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RTX 4060", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce RTX 4060 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("Radeon (TM)", "Google Inc. (AMD)", "ANGLE (AMD, AMD Radeon(TM) Graphics Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RX 6600", "Google Inc. (AMD)", "ANGLE (AMD, AMD Radeon RX 6600 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RX 7600", "Google Inc. (AMD)", "ANGLE (AMD, AMD Radeon RX 7600 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("Radeon 780M", "Google Inc. (AMD)", "ANGLE (AMD, AMD Radeon 780M Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("GTX 1660 Ti", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce GTX 1660 Ti Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RTX 2060", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce RTX 2060 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("RTX 4050", "Google Inc. (NVIDIA)", "ANGLE (NVIDIA, NVIDIA GeForce RTX 4050 Direct3D11 vs_5_0 ps_5_0, D3D11)"),
    ("Arc A380", "Google Inc. (Intel)", "ANGLE (Intel, Intel(R) Arc(TM) A380 Graphics Direct3D11 vs_5_0 ps_5_0, D3D11)"),
];

const SCREENS: &[(u32, u32, f64)] = &[
    (1366, 768, 1.0), (1536, 864, 1.25), (1600, 900, 1.0),
    (1920, 1080, 1.0), (2560, 1440, 1.0), (1280, 720, 1.0),
    (1280, 800, 1.0), (1440, 900, 1.0), (1920, 1200, 1.25),
    (2880, 1800, 2.0),
];

const LANGSETS: &[&[&str]] = &[
    &["id-ID", "en-US", "en"],
    &["en-US", "en"],
    &["id-ID", "id", "en-US", "en"],
    &["en-GB", "en"],
    &["ms-MY", "en-US", "en"],
    &["en-US", "id-ID", "en"],
    &["id-ID", "en"],
];

const NOTABRANDS: &[(&str, &str)] = &[
    ("Not_A Brand", "24"),
    ("Not.A/Brand", "8"),
    ("Not?A_Brand", "99"),
    ("Not/A)Brand", "9"),
];

/// DECK ANTI-KEMBAR: kombinasi inti (GPU + layar + bahasa + notabrand) dari
/// K profil terakhir yang dibangkitkan proses ini. Random murni bisa kebetulan
/// memilih kombinasi yang sama berkali-kali dalam satu batch (45 akun tanpa
/// pengulangan berdekatan wajib) — generate() menghindari deck ini.
fn deck_terakhir() -> &'static Mutex<VecDeque<String>> {
    static D: OnceLock<Mutex<VecDeque<String>>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(VecDeque::new()))
}

impl DeviceProfile {
    pub fn generate() -> DeviceProfile {
        let mut rng = rand::thread_rng();
        let &(maj, build) = &CHROME_VERSIONS[rng.gen_range(0..CHROME_VERSIONS.len())];
        // pilih kombinasi inti sambil menghindari kombinasi akun terakhir
        let (gpu, scr, langset, nab) = {
            let mut deck = deck_terakhir().lock().unwrap();
            let mut gpu: &(&str, &str, &str) = &GPUS[0];
            let mut scr: &(u32, u32, f64) = &SCREENS[0];
            let mut langset: &[&str] = LANGSETS[0];
            let mut nab: &(&str, &str) = &NOTABRANDS[0];
            let mut key = String::new();
            for _ in 0..8 {
                gpu = &GPUS[rng.gen_range(0..GPUS.len())];
                scr = &SCREENS[rng.gen_range(0..SCREENS.len())];
                langset = LANGSETS[rng.gen_range(0..LANGSETS.len())];
                nab = &NOTABRANDS[rng.gen_range(0..NOTABRANDS.len())];
                key = format!("{}|{}x{}|{}|{}", gpu.0, scr.0, scr.1, langset[0], nab.0);
                if !deck.contains(&key) {
                    break;
                }
            }
            deck.push_back(key);
            while deck.len() > 6 {
                deck.pop_front();
            }
            (gpu, scr, langset, nab)
        };
        let (gname, gvend, grend) = *gpu;
        let (w, h, dpr) = *scr;
        DeviceProfile {
            seed: crypt::random_hex(16),
            major: maj,
            build,
            patch: 40 + rng.gen_range(0..160),
            platform_ver: if rng.gen_bool(0.35) {
                String::from("10.0.0")
            } else {
                ["13.0.0", "14.0.0", "15.0.0"][rng.gen_range(0..3)].to_string()
            },
            notabrand: (nab.0.to_string(), nab.1.to_string()),
            langs: langset.iter().map(|s| s.to_string()).collect(),
            screen_w: w,
            screen_h: h,
            dpr,
            taskbar: 40 + rng.gen_range(0..9),
            cores: [4u32, 6, 8, 8, 12, 16][rng.gen_range(0..6)],
            mem: [4u32, 8][rng.gen_range(0..2)],
            gpu_name: gname.to_string(),
            gpu_vendor: gvend.to_string(),
            gpu_renderer: grend.to_string(),
            win_w: 500 + rng.gen_range(0..101),
            win_h: 740 + rng.gen_range(0..101),
            device_mid: crate::net::generate_uuid_v4(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "seed": self.seed,
            "major": self.major,
            "build": self.build,
            "patch": self.patch,
            "platformVer": self.platform_ver,
            "notabrand": [self.notabrand.0, self.notabrand.1],
            "langs": self.langs,
            "screenW": self.screen_w,
            "screenH": self.screen_h,
            "dpr": self.dpr,
            "taskbar": self.taskbar,
            "cores": self.cores,
            "mem": self.mem,
            "gpuName": self.gpu_name,
            "gpuVendor": self.gpu_vendor,
            "gpuRenderer": self.gpu_renderer,
            "winW": self.win_w,
            "winH": self.win_h,
            "deviceMid": self.device_mid,
        })
    }

    pub fn from_value(v: &Value) -> Option<DeviceProfile> {
        let g = |k: &str| v.get(k);
        let seed = g("seed")?.as_str()?.to_string();
        let major = g("major")?.as_u64()? as u32;
        if seed.is_empty() || major == 0 {
            return None;
        }
        Some(DeviceProfile {
            seed,
            major,
            build: g("build").and_then(|x| x.as_u64()).unwrap_or(6778) as u32,
            patch: g("patch").and_then(|x| x.as_u64()).unwrap_or(85) as u32,
            platform_ver: g("platformVer").and_then(|x| x.as_str()).unwrap_or("15.0.0").to_string(),
            notabrand: g("notabrand")
                .and_then(|x| x.as_array())
                .and_then(|a| {
                    let first = a.first()?.as_str()?.to_string();
                    let second = a.get(1)?.as_str()?.to_string();
                    Some((first, second))
                })
                .unwrap_or((String::from("Not_A Brand"), String::from("24"))),
            langs: g("langs")
                .and_then(|x| x.as_array())
                .map(|a| a.iter().filter_map(|s| s.as_str().map(|s| s.to_string())).collect::<Vec<_>>())
                .filter(|a| !a.is_empty())
                .unwrap_or_else(|| vec![String::from("en-US"), String::from("en")]),
            screen_w: g("screenW").and_then(|x| x.as_u64()).unwrap_or(1920) as u32,
            screen_h: g("screenH").and_then(|x| x.as_u64()).unwrap_or(1080) as u32,
            dpr: g("dpr").and_then(|x| x.as_f64()).unwrap_or(1.0),
            taskbar: g("taskbar").and_then(|x| x.as_u64()).unwrap_or(40) as u32,
            cores: g("cores").and_then(|x| x.as_u64()).unwrap_or(8) as u32,
            mem: g("mem").and_then(|x| x.as_u64()).unwrap_or(8) as u32,
            gpu_name: g("gpuName").and_then(|x| x.as_str()).unwrap_or("Intel UHD 620").to_string(),
            gpu_vendor: g("gpuVendor").and_then(|x| x.as_str()).unwrap_or("Google Inc. (Intel)").to_string(),
            gpu_renderer: g("gpuRenderer").and_then(|x| x.as_str())
                .unwrap_or("ANGLE (Intel, Intel(R) UHD Graphics 620 Direct3D11 vs_5_0 ps_5_0, D3D11)")
                .to_string(),
            win_w: g("winW").and_then(|x| x.as_u64()).unwrap_or(520) as u32,
            win_h: g("winH").and_then(|x| x.as_u64()).unwrap_or(760) as u32,
            device_mid: g("deviceMid").and_then(|x| x.as_str()).unwrap_or_default().to_string(),
        })
    }

    pub fn user_agent(&self) -> String {
        format!(
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{}.0.0.0 Safari/537.36",
            self.major
        )
    }

    fn chrome_full(&self) -> String {
        format!("{}.0.{}.{}", self.major, self.build, self.patch)
    }

    fn brands(&self) -> Vec<(String, String)> {
        vec![
            (String::from("Google Chrome"), self.major.to_string()),
            (String::from("Chromium"), self.major.to_string()),
            (self.notabrand.0.clone(), self.notabrand.1.clone()),
        ]
    }

    /// Flag Chrome agar jendela browser lahir dengan identitas device ini.
    pub fn chrome_flags(&self) -> Vec<String> {
        vec![
            format!("--user-agent={}", self.user_agent()),
            format!("--lang={}", self.langs.first().map(|s| s.as_str()).unwrap_or("en-US")),
        ]
    }

    /// Skrip spoofing yang dijalankan SEBELUM skrip halaman (CDP + halaman captcha lokal).
    pub fn spoof_script(&self) -> String {
        let brands_json = serde_json::to_string(
            &self.brands().iter().map(|(b, v)| vec![b.clone(), v.clone()]).collect::<Vec<_>>(),
        )
        .unwrap_or_default();
        let langs_json = serde_json::to_string(&self.langs).unwrap_or_default();
        // bilangan bulat 32-bit dari seed — dipakai noise canvas/audio (deterministik)
        let seed_int: u32 = u32::from_str_radix(&self.seed[..8.min(self.seed.len())], 16).unwrap_or(0x9E37_79B9);
        // A/B test: ZR_NO_FONT_SPOOF=1 mematikan lapisan font cloaking
        let font_spoof = match std::env::var("ZR_NO_FONT_SPOOF") {
            Ok(v) => !(v == "0" || v.eq_ignore_ascii_case("false")),
            Err(_) => true,
        };
        let font_block = if font_spoof { FONT_CLOAK_BLOCK } else { "" };
        String::from(
            r#"(function(){
  if (window.__zrDev) return; window.__zrDev = 1;
  var UA = "__UA__", PVER = "__PVER__", FULL = "__FULL__";
  var BRANDS = __BRANDS__, LANGS = __LANGS__;
  var CORES = __CORES__, MEM = __MEM__;
  var SCR = { w: __W__, h: __H__, dpr: __DPR__, top: __TOP__, ww: __WINW__, wh: __WINH__ };
  var GPUV = __GPUV__, GPUR = __GPUR__;
  function seedGen(str){var h=1779033703^str.length;for(var i=0;i<str.length;i++){h=Math.imul(h^str.charCodeAt(i),3432918353);h=(h<<13)|(h>>>19);}return function(){h=Math.imul(h^(h>>>16),2246822507);h=Math.imul(h^(h>>>13),3266489909);return (h^=h>>>16)>>>0;};}
  var sfn = seedGen("__SEED__");
  function dp(o,k,g){try{Object.defineProperty(o,k,{get:g,configurable:true});}catch(e){}}
  dp(navigator,'userAgent',function(){return UA;});
  dp(navigator,'appVersion',function(){return UA.replace(/^Mozilla\//,'');});
  dp(navigator,'platform',function(){return 'Win32';});
  dp(navigator,'vendor',function(){return 'Google Inc.';});
  dp(navigator,'hardwareConcurrency',function(){return CORES;});
  dp(navigator,'deviceMemory',function(){return MEM;});
  dp(navigator,'maxTouchPoints',function(){return 0;});
  dp(navigator,'webdriver',function(){return false;});
  dp(navigator,'language',function(){return LANGS[0];});
  dp(navigator,'languages',function(){return LANGS.slice();});
  try {
    var brands = BRANDS.map(function(b){return {brand:b[0],version:b[1]};});
    var uad = { brands: brands, mobile: false, platform: 'Windows' };
    uad.getHighEntropyValues = function(hints){
      var out = {};
      (hints||[]).forEach(function(h){
        if (h==='architecture') out[h]='x86';
        else if (h==='bitness') out[h]='64';
        else if (h==='model') out[h]='';
        else if (h==='platform') out[h]='Windows';
        else if (h==='platformVersion') out[h]=PVER;
        else if (h==='uaFullVersion') out[h]=FULL;
        else if (h==='fullVersionList') out[h]=BRANDS.map(function(b){return {brand:b[0],version:b[1]==='24'||b[1]==='8'||b[1]==='99'||b[1]==='9'?b[1]+'.0.0.0':FULL};});
        else if (h==='wow64') out[h]=false;
        else if (h==='formFactors') out[h]=['Desktop'];
      });
      return Promise.resolve(out);
    };
    uad.toJSON = function(){ return { brands: brands, mobile: false, platform: 'Windows' }; };
    dp(navigator,'userAgentData',function(){ return uad; });
  } catch(e) {}
  try {
    var s = window.screen;
    dp(s,'width',function(){return SCR.w;});
    dp(s,'height',function(){return SCR.h;});
    dp(s,'availWidth',function(){return SCR.w;});
    dp(s,'availHeight',function(){return SCR.h - SCR.top;});
    dp(s,'availLeft',function(){return 0;});
    dp(s,'availTop',function(){return 0;});
    dp(s,'colorDepth',function(){return 24;});
    dp(s,'pixelDepth',function(){return 24;});
    dp(window,'devicePixelRatio',function(){return SCR.dpr;});
    dp(window,'outerWidth',function(){return Math.min(SCR.w, SCR.ww);});
    dp(window,'outerHeight',function(){return Math.min(SCR.h, SCR.wh);});
  } catch(e) {}
  try {
    var protos = [];
    if (window.WebGLRenderingContext) protos.push(WebGLRenderingContext.prototype);
    if (window.WebGL2RenderingContext) protos.push(WebGL2RenderingContext.prototype);
    protos.forEach(function(pr){
      var orig = pr.getParameter;
      pr.getParameter = function(p){
        if (p===37445) return GPUV;
        if (p===37446) return GPUR;
        return orig.apply(this, arguments);
      };
      // hash gambar WebGL via readPixels juga diberi noise deterministik per
      // device — GPU asli yang sama tidak lagi menghasilkan hash yang sama
      if (pr.readPixels){
        var origRP = pr.readPixels;
        pr.readPixels = function(){
          origRP.apply(this, arguments);
          try {
            var px = arguments[6];
            if (px && px.length){
              for (var i=0;i<px.length;i+=4){
                var v = px[i];
                px[i] = (px[i] + ((((v * 2654435761 + __SEEDINT__) >>> 9) % 3) - 1)) & 255;
              }
            }
          } catch(e){}
        };
      }
    });
  } catch(e) {}
  try {
    // noise canvas murni turunan (seed, nilai piksel) — TANPA urutan panggilan:
    // konten sama + device sama -> hash stabil; device beda -> hash beda.
    var origGet = CanvasRenderingContext2D.prototype.getImageData;
    CanvasRenderingContext2D.prototype.getImageData = function(){
      var d = origGet.apply(this, arguments);
      try {
        var a = d.data, n = a.length;
        for (var i=0;i<n;i+=16){
          var v = a[i];
          a[i] = (a[i] + ((((v * 2654435761 + __SEEDINT__) >>> 9) % 3) - 1)) & 255;
          var v2 = a[i+1];
          a[i+1] = (a[i+1] + ((((v2 * 40503 + __SEEDINT__) >>> 9) % 3) - 1)) & 255;
        }
      } catch(e){}
      return d;
    };
    var noiseCanvas = function(cv){
      var w=cv.width,h=cv.height;
      if (!w||!h) return cv;
      var off=document.createElement('canvas'); off.width=w; off.height=h;
      var c2=off.getContext('2d'); c2.drawImage(cv,0,0);
      var d=c2.getImageData(0,0,w,h);
      c2.putImageData(d,0,0);
      return off;
    };
    var origURL = HTMLCanvasElement.prototype.toDataURL;
    HTMLCanvasElement.prototype.toDataURL = function(){
      try { return origURL.apply(noiseCanvas(this), arguments); }
      catch(e){ return origURL.apply(this, arguments); }
    };
    var origBlob = HTMLCanvasElement.prototype.toBlob;
    HTMLCanvasElement.prototype.toBlob = function(){
      var args = arguments;
      try { return origBlob.apply(noiseCanvas(this), args); }
      catch(e){ return origBlob.apply(this, args); }
    };
  } catch(e) {}
  try {
    // noise audio juga turunan posisi+seed (bukan aliran acak) — stabil per device
    var origCh = AudioBuffer.prototype.getChannelData;
    AudioBuffer.prototype.getChannelData = function(){
      var d = origCh.apply(this, arguments);
      try {
        if (!d.__zrA){
          d.__zrA = 1;
          for (var i=0;i<d.length;i+=733){
            if (isFinite(d[i])) d[i] = d[i] + ((((i * 2654435761) ^ __SEEDINT__) >>> 8) % 17) * 1e-9;
          }
        }
      } catch(e){}
      return d;
    };
  } catch(e) {}
  __FONTBLOCK__
  try {
    // tutup bocoran WebRTC: kandidat ICE membebankan IP lokal mesin dan (lewat
    // STUN yang TIDAK lewat proxy HTTP) IP publik asli — server melihat jaringan
    // sebenarnya walau halaman diakses lewat proxy. Matikan total di halaman.
    try { delete window.RTCPeerConnection; } catch(e) {}
    try { delete window.webkitRTCPeerConnection; } catch(e) {}
    try { delete window.RTCDataChannel; } catch(e) {}
    try { window.RTCPeerConnection = undefined; } catch(e) {}
    try { window.webkitRTCPeerConnection = undefined; } catch(e) {}
  } catch(e) {}
})();
"#,
        )
        .replace("__FONTBLOCK__", font_block)
        .replace("__UA__", &self.user_agent())
        .replace("__PVER__", &self.platform_ver)
        .replace("__FULL__", &self.chrome_full())
        .replace("__BRANDS__", &brands_json)
        .replace("__LANGS__", &langs_json)
        .replace("__CORES__", &self.cores.to_string())
        .replace("__MEM__", &self.mem.to_string())
        .replace("__W__", &self.screen_w.to_string())
        .replace("__H__", &self.screen_h.to_string())
        .replace("__DPR__", &format!("{}", self.dpr))
        .replace("__TOP__", &self.taskbar.to_string())
        .replace("__WINW__", &self.win_w.to_string())
        .replace("__WINH__", &self.win_h.to_string())
        .replace("__GPUV__", &serde_json::to_string(&self.gpu_vendor).unwrap_or_default())
        .replace("__GPUR__", &serde_json::to_string(&self.gpu_renderer).unwrap_or_default())
        .replace("__SEEDINT__", &seed_int.to_string())
        .replace("__SEED__", &self.seed)
    }
}

// ---------- device aktif (untuk header API + jendela yang sedang dibuka) ----------

static ACTIVE: Mutex<Option<DeviceProfile>> = Mutex::new(None);

tokio::task_local! {
    static TASK_ACTIVE: std::cell::RefCell<Option<DeviceProfile>>;
}

pub async fn scope_device<F>(p: Option<DeviceProfile>, fut: F) -> F::Output
where
    F: std::future::Future,
{
    TASK_ACTIVE.scope(std::cell::RefCell::new(p), fut).await
}

pub fn set_active(p: Option<DeviceProfile>) {
    let handled = TASK_ACTIVE
        .try_with(|cell| {
            *cell.borrow_mut() = p.clone();
        })
        .is_ok();
    if !handled {
        *ACTIVE.lock().unwrap() = p;
    }
}

pub fn active() -> Option<DeviceProfile> {
    if let Ok(p) = TASK_ACTIVE.try_with(|cell| cell.borrow().clone()) {
        if p.is_some() {
            return p;
        }
    }
    ACTIVE.lock().unwrap().clone()
}

/// X-Device-Mid milik akun yang sedang aktif (bila ada) — dipakai header
/// billing/balance/claim supaya tiap akun dihitung sebagai device berbeda.
pub fn active_device_mid() -> Option<String> {
    active().map(|d| d.device_mid).filter(|s| !s.is_empty())
}

/// Header sesi ZCode (persis buildZCodeSourceHeadersFromContext di aplikasi)
/// dengan deviceMid akun aktif — smart_fetch memakainya untuk zcode.z.ai
/// sehingga alur OAuth CLI terlihat seperti sesi aplikasi asli akun itu.
pub fn zcode_session_headers() -> Vec<(String, String)> {
    let Some(d) = active() else { return Vec::new() };
    let ver = crate::net::zcode_app_version();
    vec![
        (String::from("User-Agent"), format!("ZCode/{}", ver)),
        (String::from("X-ZCode-App-Version"), ver),
        (
            String::from("X-Platform"),
            crate::net::client_platform_key(),
        ),
        (String::from("X-Device-Mid"), d.device_mid),
        (String::from("X-Release-Channel"), String::from("stable")),
        (String::from("X-Client-Language"), String::from("id-ID")),
        (String::from("X-Client-Timezone"), String::from("Asia/Jakarta")),
        (String::from("HTTP-Referer"), String::from("https://zcode.z.ai")),
        (String::from("X-Title"), String::from("Z Code@electron")),
        (String::from("Accept"), String::from("application/json")),
    ]
}

/// Header HTTP konsisten dengan device aktif (untuk request ke chat.z.ai).
pub fn http_headers() -> Vec<(String, String)> {
    let Some(d) = active() else { return Vec::new() };
    let brands = d.brands();
    let sec_ch_ua = brands
        .iter()
        .map(|(b, v)| format!("\"{}\";v=\"{}\"", b, v))
        .collect::<Vec<_>>()
        .join(", ");
    vec![
        (String::from("accept"), String::from("*/*")),
        (String::from("user-agent"), d.user_agent()),
        (String::from("accept-language"), d.langs.join(",")),
        (String::from("sec-ch-ua"), sec_ch_ua),
        (String::from("sec-ch-ua-mobile"), String::from("?0")),
        (String::from("sec-ch-ua-platform"), String::from("\"Windows\"")),
        (String::from("sec-fetch-dest"), String::from("empty")),
        (String::from("sec-fetch-mode"), String::from("cors")),
        (String::from("sec-fetch-site"), String::from("same-origin")),
    ]
}

/// Request ke chat.z.ai tanpa UA eksplisit ikut memakai identitas device aktif.
pub fn request_needs_device_headers(url: &str, headers: &[(String, String)]) -> bool {
    if active().is_none() {
        return false;
    }
    if headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("user-agent")) {
        return false;
    }
    match url::Url::parse(url) {
        Ok(u) => u.host_str().map(|h| h.eq_ignore_ascii_case("chat.z.ai")).unwrap_or(false),
        Err(_) => false,
    }
}

/// Profil device milik akun (dari meta.json) — bila akun lama belum punya,
/// buat profil baru sekali lalu simpan supaya konsisten untuk masa depan.
/// Profil lama yang belum punya deviceMid diisi sekali lalu disimpan ulang.
pub fn ensure_for_account(name: &str, meta: &Value) -> DeviceProfile {
    if let Some(mut p) = meta.get("deviceProfile").and_then(|v| DeviceProfile::from_value(v)) {
        if p.device_mid.is_empty() {
            p.device_mid = crate::net::generate_uuid_v4();
            let mut patch = Map::new();
            patch.insert(String::from("deviceProfile"), p.to_json());
            store::save_account_meta(name, &patch);
        }
        return p;
    }
    let p = DeviceProfile::generate();
    let mut patch = Map::new();
    patch.insert(String::from("deviceProfile"), p.to_json());
    store::save_account_meta(name, &patch);
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spoof_script_tanpa_token_sisa_dan_bisa_ditulis() {
        let p = DeviceProfile::generate();
        let s = p.spoof_script();
        for token in ["__UA__", "__SEED__", "__BRANDS__", "__GPUR__", "__DPR__", "__FULL__"] {
            assert!(!s.contains(token), "token {} masih tersisa", token);
        }
        assert!(s.contains("__zrDev"));
        assert!(p.to_json().get("seed").is_some());
        let round = DeviceProfile::from_value(&p.to_json()).expect("profil harus terbaca balik");
        assert_eq!(round.seed, p.seed);
        assert_eq!(round.gpu_renderer, p.gpu_renderer);
        std::fs::write(std::env::temp_dir().join("zr-spoof-test.js"), &s).unwrap();
    }
}
