// custom_mail/otp.rs — Mesin ekstraksi kode OTP & link verifikasi setara tmailgo.com
// (diselaraskan dengan logika skor OTP/link tmailgo.com hasil inspeksi REA).
#![allow(dead_code)]

use regex::Regex;
use std::sync::OnceLock;
use url::Url;

#[derive(Clone, Debug, Default)]
pub struct InboxMessage {
    pub id: String,
    pub recipient: String,
    pub sender: String,
    pub sender_name: String,
    pub subject: String,
    pub preview: String,
    pub body_text: String,
    pub body_html: String,
    pub received_at: String,
    pub otp_code: Option<String>,
    pub verify_link: Option<String>,
    pub verify_label: Option<String>,
    pub zai_verify_link: Option<String>,
}

impl InboxMessage {
    /// Lengkapi field `otp_code`, `verify_link`, `verify_label`, dan `zai_verify_link`
    /// dari subject + body teks/HTML.
    pub fn enrich(&mut self) {
        let body_for_zai = if !self.body_text.trim().is_empty() || !self.body_html.trim().is_empty() {
            format!("{}\n{}", self.body_text, self.body_html)
        } else {
            self.preview.clone()
        };
        if self.zai_verify_link.is_none() {
            self.zai_verify_link = extract_zai_verify_link(&body_for_zai)
                .or_else(|| extract_zai_verify_link(&self.preview));
        }
        if self.otp_code.is_none() {
            self.otp_code = extract_otp_code(&self.subject, &self.body_text, &self.body_html);
        }
        if self.verify_link.is_none() {
            if let Some(zl) = &self.zai_verify_link {
                self.verify_link = Some(zl.clone());
                self.verify_label = Some(String::from("Verify Z.ai"));
            } else if let Some((url, label)) =
                extract_verify_link(&self.subject, &self.body_text, &self.body_html)
            {
                self.verify_link = Some(url);
                self.verify_label = Some(label);
            }
        }
        if self.preview.trim().is_empty() {
            let txt = if !self.body_text.trim().is_empty() {
                self.body_text.trim().to_string()
            } else {
                html_to_visible_text(&self.body_html)
            };
            self.preview = txt
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(160)
                .collect();
        }
    }
}

/// Decode entitas HTML umum + entitas numerik desimal/heksa dan buang karakter zero-width.
pub fn decode_html_entities(input: &str) -> String {
    static RE_ENT: OnceLock<Regex> = OnceLock::new();
    let re = RE_ENT.get_or_init(|| {
        Regex::new(r"(?i)&(?:#x([0-9a-f]{1,6})|#([0-9]{1,7})|([a-z][a-z0-9]+));?").unwrap()
    });
    let replaced = re.replace_all(input, |caps: &regex::Captures| {
        if let Some(hex) = caps.get(1) {
            if let Ok(cp) = u32::from_str_radix(hex.as_str(), 16) {
                if matches!(cp, 0x200B | 0x200C | 0x200D | 0xFEFF) {
                    return String::new();
                }
                if let Some(ch) = char::from_u32(cp) {
                    return ch.to_string();
                }
            }
        } else if let Some(dec) = caps.get(2) {
            if let Ok(cp) = dec.as_str().parse::<u32>() {
                if matches!(cp, 0x200B | 0x200C | 0x200D | 0xFEFF) {
                    return String::new();
                }
                if let Some(ch) = char::from_u32(cp) {
                    return ch.to_string();
                }
            }
        } else if let Some(name) = caps.get(3) {
            let mapped = match name.as_str().to_lowercase().as_str() {
                "amp" => Some("&"),
                "apos" => Some("'"),
                "gt" => Some(">"),
                "lt" => Some("<"),
                "nbsp" => Some(" "),
                "quot" => Some("\""),
                "colon" => Some(":"),
                "dash" => Some("-"),
                "ndash" => Some("-"),
                "mdash" => Some("-"),
                "zwnj" | "zwj" | "shy" | "lrm" | "rlm" => Some(""),
                _ => None,
            };
            if let Some(m) = mapped {
                return m.to_string();
            }
        }
        caps[0].to_string()
    });
    replaced
        .chars()
        .filter(|&c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'))
        .collect()
}

/// Konversi HTML email menjadi teks terlihat bersih (buang `<style>`, `<script>`, komentar, tag).
pub fn html_to_visible_text(html: &str) -> String {
    if html.trim().is_empty() {
        return String::new();
    }
    static RE_BLOCKS: OnceLock<Regex> = OnceLock::new();
    static RE_COMMENT: OnceLock<Regex> = OnceLock::new();
    static RE_HIDDEN: OnceLock<Regex> = OnceLock::new();
    static RE_TAG: OnceLock<Regex> = OnceLock::new();

    let re_blocks = RE_BLOCKS.get_or_init(|| {
        Regex::new(r"(?is)<(?:style|script|noscript|template|head|svg|title)\b[^>]*>.*?</(?:style|script|noscript|template|head|svg|title)\s*>").unwrap()
    });
    let re_comment = RE_COMMENT.get_or_init(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    let re_hidden = RE_HIDDEN.get_or_init(|| {
        Regex::new(r#"(?is)<(?:span|div|p)\b[^>]*(?:display\s*:\s*none|visibility\s*:\s*hidden|font-size\s*:\s*0|opacity\s*:\s*0)[^>]*>.*?</(?:span|div|p)\s*>"#).unwrap()
    });
    let re_tag = RE_TAG.get_or_init(|| Regex::new(r"<[^>]{1,4096}>").unwrap());

    let s = re_blocks.replace_all(html, " ");
    let s = re_comment.replace_all(&s, " ");
    let s = re_hidden.replace_all(&s, " ");
    let s = re_tag.replace_all(&s, " ");
    let decoded = decode_html_entities(&s);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Ekstrak link verifikasi `https://chat.z.ai/auth/verify?...token=...` (juga decode `&amp;`).
pub fn extract_zai_verify_link(input: &str) -> Option<String> {
    static RE_ZAI: OnceLock<Regex> = OnceLock::new();
    let re = RE_ZAI.get_or_init(|| {
        Regex::new(r#"(?i)https://chat\.z\.ai/auth/verify[^\s"'<>\\)]+"#).unwrap()
    });
    for m in re.find_iter(input) {
        let cleaned = decode_html_entities(m.as_str())
            .trim_end_matches(['.', ',', ';', ']', ')'])
            .to_string();
        if cleaned.to_lowercase().contains("token=") {
            return Some(cleaned);
        }
    }
    None
}

fn slice_chars(s: &str, start_byte: usize, end_byte: usize, before: usize, after: usize) -> (&str, &str) {
    let mut lb = start_byte.saturating_sub(before);
    while lb > 0 && !s.is_char_boundary(lb) {
        lb -= 1;
    }
    let mut rb = (end_byte + after).min(s.len());
    while rb < s.len() && !s.is_char_boundary(rb) {
        rb += 1;
    }
    (&s[lb..start_byte], &s[end_byte..rb])
}

/// Ekstrak kode OTP/verifikasi terbaik (4–8 digit atau kode alfanumerik) dengan sistem skor
/// dan filter false-positive setara tmailgo.com.
pub fn extract_otp_code(subject: &str, body_text: &str, body_html: &str) -> Option<String> {
    static RE_NUM: OnceLock<Regex> = OnceLock::new();
    static RE_SPLIT_NUM: OnceLock<Regex> = OnceLock::new();
    static RE_ALNUM: OnceLock<Regex> = OnceLock::new();
    static RE_STRONG_OTP: OnceLock<Regex> = OnceLock::new();
    static RE_VERIFY_CTX: OnceLock<Regex> = OnceLock::new();
    static RE_CODE_WORD: OnceLock<Regex> = OnceLock::new();
    static RE_DIRECT_BEFORE: OnceLock<Regex> = OnceLock::new();
    static RE_DIRECT_AFTER: OnceLock<Regex> = OnceLock::new();
    static RE_FALSE_BEFORE: OnceLock<Regex> = OnceLock::new();
    static RE_FALSE_AFTER: OnceLock<Regex> = OnceLock::new();
    static RE_ORDER_BEFORE: OnceLock<Regex> = OnceLock::new();
    static RE_PHONE_BEFORE: OnceLock<Regex> = OnceLock::new();

    let re_num = RE_NUM.get_or_init(|| Regex::new(r"\b(\d{4,8})\b").unwrap());
    let re_split_num = RE_SPLIT_NUM.get_or_init(|| Regex::new(r"\b(\d{3})[\s\-](\d{3})\b").unwrap());
    let re_alnum = RE_ALNUM.get_or_init(|| Regex::new(r"\b([A-Z0-9]{6,8})\b").unwrap());

    let re_strong_otp = RE_STRONG_OTP.get_or_init(|| {
        Regex::new(r"(?i)\b(?:otp|one[\s\-]?time|single[\s\-]?use|pass[\s\-]?code|pin|2fa|mfa|totp|two[\s\-]?factor|two[\s\-]?step)\b|kode\s+(?:verifikasi|keamanan|otp)").unwrap()
    });
    let re_verify_ctx = RE_VERIFY_CTX.get_or_init(|| {
        Regex::new(r"(?i)\b(?:verification|verify|verifying|security|login|log[\s\-]?in|sign[\s\-]?in|sign[\s\-]?up|register|registration|authenticate|authentication|confirm|confirmation|activate|activation|password\s+reset|verifikasi|keamanan|masuk|daftar)\b").unwrap()
    });
    let re_code_word = RE_CODE_WORD.get_or_init(|| {
        Regex::new(r"(?i)\b(?:code|codes|passcode|pin|otp|token|kode)\b").unwrap()
    });
    let re_direct_before = RE_DIRECT_BEFORE.get_or_init(|| {
        Regex::new(r"(?i)(?:(?:verification|security|login|sign[\s\-]?in|confirmation|activation|one[\s\-]?time|otp|passcode|pin|kode(?:\s+verifikasi|\s+otp|\s+keamanan)?)\s*(?:code|passcode|pin|otp)?\s*(?:is|are|adalah|:|=)\s*|\b(?:use|enter|input|type|masukkan|gunakan)\s+(?:the\s+|this\s+|your\s+)?(?:verification\s+|security\s+|login\s+|confirmation\s+)?(?:code|passcode|otp|kode)\s*[:=]?\s*)$").unwrap()
    });
    let re_direct_after = RE_DIRECT_AFTER.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:is|adalah)\s+(?:your|the)\s+(?:[a-z0-9._\-]+\s+){0,2}?(?:verification|security|login|sign[\s\-]?in|confirmation|one[\s\-]?time|verifikasi)?\s*(?:code|passcode|pin|otp|kode)\b").unwrap()
    });
    let re_false_before = RE_FALSE_BEFORE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:area|zip|postal|post|country|dial|calling|promo(?:tional)?|discount|coupon|voucher|offer|referral|invite|error|status|http|swift|bic|iban|routing|sku|upc|ean|isbn|product|item|model|batch|lot|hex|color|tracking|tax|vat|gst|billing|flight|port|copyright|©)\s*(?:codes?|numbers?|ids?)?\s*(?:is|are|:|=|-|#)?\s*$").unwrap()
    });
    let re_false_after = RE_FALSE_AFTER.get_or_init(|| {
        Regex::new(r"(?i)^\s*(?:is|are|:|=|-)?\s*(?:your|the|a|an|our)?\s*(?:area|zip|postal|promo|discount|coupon|voucher|referral|error|status|http|tracking|invoice|order)\s+(?:codes?|numbers?|ids?)\b").unwrap()
    });
    let re_order_before = RE_ORDER_BEFORE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:order|invoice|receipt|reference|ref|tracking|transaction|ticket|shipment|package|claim|case)\s*(?:number|no\.?|id|#|:|-)?\s*$").unwrap()
    });
    let re_phone_before = RE_PHONE_BEFORE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:phone|telephone|mobile|cell|tel|fax|call|dial|whatsapp|wa)\s*(?:number|no\.?|at|#|:|-)?\s*$").unwrap()
    });

    let subj_clean = decode_html_entities(subject).trim().to_string();
    let text_clean = if !body_text.trim().is_empty() {
        decode_html_entities(body_text)
    } else {
        String::new()
    };
    let html_clean = if !body_html.trim().is_empty() {
        html_to_visible_text(body_html)
    } else {
        String::new()
    };

    let sources: Vec<(&str, i32)> = vec![
        (&subj_clean, 10),
        (&text_clean, 7),
        (&html_clean, 6),
    ];

    let mut best: Option<(String, i32)> = None;

    let score_candidate = |val: &str,
                           is_numeric: bool,
                           src: &str,
                           start: usize,
                           end: usize,
                           base_w: i32,
                           subj: &str|
     -> Option<i32> {
        if is_numeric && val.len() == 4 {
            if let Ok(n) = val.parse::<u32>() {
                // Hindari tahun kalender (1990..=2035) kecuali ada hubungan langsung di teks
                if (1990..=2035).contains(&n) {
                    let (b, a) = slice_chars(src, start, end, 48, 48);
                    if !re_direct_before.is_match(b) && !re_direct_after.is_match(a) {
                        return None;
                    }
                }
            }
        }
        // Hindari token di dalam URL atau email atau warna hex `#123456`
        if start > 0 {
            let prev = src.as_bytes()[start - 1];
            if prev == b'#' || prev == b'/' || prev == b'@' {
                return None;
            }
        }
        let (before, after) = slice_chars(src, start, end, 72, 72);
        let window = format!("{}{}", before, after);
        if re_false_before.is_match(before)
            || re_false_after.is_match(after)
            || re_order_before.is_match(before)
            || re_phone_before.is_match(before)
        {
            return None;
        }
        let direct = re_direct_before.is_match(before) || re_direct_after.is_match(after);
        let has_strong = re_strong_otp.is_match(&window) || re_strong_otp.is_match(subj);
        let has_verify = re_verify_ctx.is_match(&window) || re_verify_ctx.is_match(subj);
        let has_code_word = re_code_word.is_match(&window) || re_code_word.is_match(subj);

        let mut score = base_w;
        if direct {
            score += 14;
        }
        if has_strong {
            score += 10;
        }
        if has_verify {
            score += 8;
        }
        if has_code_word {
            score += 4;
        }
        if is_numeric && val.len() == 6 {
            score += 3;
        }
        if !is_numeric {
            let has_digit = val.bytes().any(|b| b.is_ascii_digit());
            let has_alpha = val.bytes().any(|b| b.is_ascii_alphabetic());
            if !(has_digit && has_alpha) {
                return None;
            }
            if !direct && !has_strong {
                score -= 6;
            }
        }

        let min_score = if is_numeric { 15 } else { 20 };
        if score >= min_score {
            Some(score)
        } else {
            None
        }
    };

    for (src, base_w) in &sources {
        if src.is_empty() {
            continue;
        }
        for caps in re_split_num.captures_iter(src) {
            let m = caps.get(0).unwrap();
            let val = format!("{}{}", &caps[1], &caps[2]);
            if let Some(sc) =
                score_candidate(&val, true, src, m.start(), m.end(), *base_w + 1, &subj_clean)
            {
                if best.as_ref().map(|(_, b)| sc > *b).unwrap_or(true) {
                    best = Some((val, sc));
                }
            }
        }
        for caps in re_num.captures_iter(src) {
            let m = caps.get(1).unwrap();
            let val = m.as_str();
            if let Some(sc) =
                score_candidate(val, true, src, m.start(), m.end(), *base_w, &subj_clean)
            {
                if best.as_ref().map(|(_, b)| sc > *b).unwrap_or(true) {
                    best = Some((val.to_string(), sc));
                }
            }
        }
        for caps in re_alnum.captures_iter(src) {
            let m = caps.get(1).unwrap();
            let val = m.as_str();
            if val.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            if let Some(sc) =
                score_candidate(val, false, src, m.start(), m.end(), *base_w, &subj_clean)
            {
                if best.as_ref().map(|(_, b)| sc > *b).unwrap_or(true) {
                    best = Some((val.to_string(), sc));
                }
            }
        }
    }

    best.map(|(v, _)| v)
}

fn is_url_root_only(u: &Url) -> bool {
    (u.path() == "/" || u.path().is_empty()) && u.query().is_none() && u.fragment().is_none()
}

fn url_has_token_signal(u: &Url) -> bool {
    static RE_KEY: OnceLock<Regex> = OnceLock::new();
    static RE_UUID: OnceLock<Regex> = OnceLock::new();
    let re_key = RE_KEY.get_or_init(|| {
        Regex::new(r"(?i)^(?:token|code|key|hash|sig|signature|ticket|magic|otp|nonce|state|challenge|verify|confirm|activate|reset|oobcode|id|t|k|c|u|data|payload)$").unwrap()
    });
    let re_uuid = RE_UUID.get_or_init(|| {
        Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").unwrap()
    });

    for (k, v) in u.query_pairs() {
        let vt = v.trim();
        if (re_key.is_match(k.as_ref()) && vt.len() >= 6) || vt.len() >= 16 {
            return true;
        }
    }
    if let Some(frag) = u.fragment() {
        if frag.len() >= 12 && frag.contains('=') {
            return true;
        }
    }
    for seg in u.path().split('/').filter(|s| !s.is_empty()) {
        if re_uuid.is_match(seg) {
            return true;
        }
        if seg.len() >= 20
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'~' | b'=' | b'-'))
            && (seg.bytes().any(|b| b.is_ascii_digit())
                || (seg.bytes().any(|b| b.is_ascii_lowercase())
                    && seg.bytes().any(|b| b.is_ascii_uppercase())))
        {
            return true;
        }
    }
    false
}

fn classify_link_label(ctx: &str, url: &str) -> String {
    let combined = format!("{} {}", ctx, url).to_lowercase();
    if combined.contains("reset") && combined.contains("password") {
        String::from("Reset Link")
    } else if combined.contains("magic") {
        String::from("Magic Link")
    } else if combined.contains("activate") {
        String::from("Activate Link")
    } else if combined.contains("confirm") {
        String::from("Confirm Link")
    } else {
        String::from("Verify Link")
    }
}

/// Ekstrak tautan verifikasi / konfirmasi / magic link terbaik dari email (setara modul `70164` tmailgo.com).
pub fn extract_verify_link(subject: &str, body_text: &str, body_html: &str) -> Option<(String, String)> {
    let combined_zai = format!("{}\n{}", body_text, body_html);
    if let Some(zl) = extract_zai_verify_link(&combined_zai) {
        return Some((zl, String::from("Verify Z.ai")));
    }

    static RE_BAD_URL: OnceLock<Regex> = OnceLock::new();
    static RE_BAD_LABEL: OnceLock<Regex> = OnceLock::new();
    static RE_GOOD_CTX: OnceLock<Regex> = OnceLock::new();
    static RE_GOOD_URL: OnceLock<Regex> = OnceLock::new();
    static RE_ANCHOR: OnceLock<Regex> = OnceLock::new();
    static RE_HREF: OnceLock<Regex> = OnceLock::new();
    static RE_PLAIN_URL: OnceLock<Regex> = OnceLock::new();

    let re_bad_url = RE_BAD_URL.get_or_init(|| {
        Regex::new(r"(?i)(?:unsubscribe|opt[\s_\-]?out|preferences|privacy|terms|cookie|help|support|faq|contact|facebook\.com|instagram\.com|twitter\.com|x\.com|linkedin\.com|youtube\.com|\.(?:png|jpg|jpeg|gif|webp|svg|ico|css|js|pdf))(?:[/?#]|$)").unwrap()
    });
    let re_bad_label = RE_BAD_LABEL.get_or_init(|| {
        Regex::new(r"(?i)\b(?:unsubscribe|opt[\s_\-]?out|privacy\s+policy|terms\s+of\s+service|help\s+center|contact\s+us|view\s+in\s+browser|billing|invoice)\b").unwrap()
    });
    let re_good_ctx = RE_GOOD_CTX.get_or_init(|| {
        Regex::new(r"(?i)\b(?:verify|verification|confirm|confirmation|activate|activation|magic[\s\-]?link|complete\s+(?:your\s+)?(?:registration|signup|verification)|reset\s+(?:your\s+)?password|verifikasi|konfirmasi|aktifkan)\b").unwrap()
    });
    let re_good_url = RE_GOOD_URL.get_or_init(|| {
        Regex::new(r"(?i)(?:/|[?&#])(?:verify|verification|confirm|confirmation|activate|activation|magic|login[\-_]?token|auth[\-_]?token|reset[\-_]?password|oobcode)(?:[=/&#?]|$)|[?&#](?:token|code|ticket|key|hash|sig)=[A-Za-z0-9._~%\-]{8,}").unwrap()
    });
    let re_anchor = RE_ANCHOR.get_or_init(|| Regex::new(r"(?is)<a\b([^>]+)>(.*?)</a>").unwrap());
    let re_href = RE_HREF.get_or_init(|| {
        Regex::new(r#"(?i)\bhref\s*=\s*(?:'([^']+)'|"([^"]+)"|([^\s>]+))"#).unwrap()
    });
    let re_plain_url =
        RE_PLAIN_URL.get_or_init(|| Regex::new(r#"https?://[^\s<>"'{}|\\^`]+"#).unwrap());

    let mut best: Option<(String, String, i32)> = None;

    if !body_html.is_empty() {
        for caps in re_anchor.captures_iter(body_html) {
            let attrs = &caps[1];
            let inner = html_to_visible_text(&caps[2]);
            let Some(href_caps) = re_href.captures(attrs) else {
                continue;
            };
            let raw_href = href_caps
                .get(1)
                .or_else(|| href_caps.get(2))
                .or_else(|| href_caps.get(3))
                .map(|m| decode_html_entities(m.as_str()))
                .unwrap_or_default();
            let cleaned = raw_href
                .trim()
                .trim_end_matches(['.', ',', ';', '!', '?'])
                .to_string();
            let Ok(parsed) = Url::parse(&cleaned) else {
                continue;
            };
            if !matches!(parsed.scheme(), "http" | "https")
                || is_url_root_only(&parsed)
                || re_bad_url.is_match(&cleaned)
                || !url_has_token_signal(&parsed)
                || re_bad_label.is_match(&inner)
            {
                continue;
            }
            let mut score = 0;
            if re_good_ctx.is_match(&inner) {
                score += 20;
            }
            if re_good_url.is_match(&cleaned) {
                score += 10;
            }
            if re_good_ctx.is_match(subject) {
                score += 8;
            }
            if score >= 18 && best.as_ref().map(|(_, _, b)| score > *b).unwrap_or(true) {
                let label = classify_link_label(
                    if inner.is_empty() { subject } else { &inner },
                    &cleaned,
                );
                best = Some((cleaned, label, score));
            }
        }
    }

    if best.is_none() && !body_text.is_empty() {
        for m in re_plain_url.find_iter(body_text) {
            let cleaned = decode_html_entities(m.as_str())
                .trim_end_matches(['.', ',', ';', '!', '?', ')', ']'])
                .to_string();
            let Ok(parsed) = Url::parse(&cleaned) else {
                continue;
            };
            if !matches!(parsed.scheme(), "http" | "https")
                || is_url_root_only(&parsed)
                || re_bad_url.is_match(&cleaned)
                || !url_has_token_signal(&parsed)
            {
                continue;
            }
            let (before, after) = slice_chars(body_text, m.start(), m.end(), 100, 48);
            let ctx = format!("{} {}", before, after);
            if re_bad_label.is_match(&ctx) {
                continue;
            }
            let mut score = 0;
            if re_good_ctx.is_match(&ctx) {
                score += 18;
            }
            if re_good_url.is_match(&cleaned) {
                score += 10;
            }
            if re_good_ctx.is_match(subject) {
                score += 8;
            }
            if score >= 18 && best.as_ref().map(|(_, _, b)| score > *b).unwrap_or(true) {
                let label = classify_link_label(&ctx, &cleaned);
                best = Some((cleaned, label, score));
            }
        }
    }

    best.map(|(u, l, _)| (u, l))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_six_digit_otp_in_english_and_indonesian() {
        assert_eq!(
            extract_otp_code(
                "Your verification code",
                "Use code 482910 to verify your login. Expires in 10 minutes.",
                ""
            ),
            Some("482910".to_string())
        );
        assert_eq!(
            extract_otp_code(
                "Kode verifikasi akun",
                "Kode verifikasi Anda adalah: 739-204. Jangan bagikan ke siapa pun.",
                ""
            ),
            Some("739204".to_string())
        );
    }

    #[test]
    fn ignores_order_numbers_years_and_phone_numbers() {
        assert_eq!(
            extract_otp_code(
                "Order receipt 2026",
                "Thank you for order #984512 placed in 2026. Call phone 884512 for help.",
                ""
            ),
            None
        );
    }

    #[test]
    fn extracts_otp_from_html_while_ignoring_hidden_styles() {
        let html = r#"
            <html><head><style>.box{color:#123456;}</style></head>
            <body>
              <span style="display:none">999999</span>
              <p>Your security code is <strong>615824</strong>.</p>
            </body></html>
        "#;
        assert_eq!(
            extract_otp_code("Security verification", "", html),
            Some("615824".to_string())
        );
    }

    #[test]
    fn extracts_zai_and_generic_verify_links_skipping_unsubscribe() {
        let html = r#"
            <a href="https://example.com/unsubscribe?token=abcdef1234567890">Unsubscribe</a>
            <a href="https://app.example.com/auth/confirm?token=xyz9876543210abcdef">Confirm your email</a>
        "#;
        let res = extract_verify_link("Confirm your email", "", html);
        assert_eq!(
            res,
            Some((
                "https://app.example.com/auth/confirm?token=xyz9876543210abcdef".to_string(),
                "Confirm Link".to_string()
            ))
        );

        let zai = extract_verify_link(
            "Verify Z.ai",
            "",
            r#"<a href="https://chat.z.ai/auth/verify?token=tok_ZAI998877&amp;email=a@alamsari.my.id">Verify</a>"#,
        );
        assert_eq!(
            zai,
            Some((
                "https://chat.z.ai/auth/verify?token=tok_ZAI998877&email=a@alamsari.my.id"
                    .to_string(),
                "Verify Z.ai".to_string()
            ))
        );
    }

    #[test]
    fn prefers_full_body_zai_link_over_truncated_preview() {
        let mut msg = InboxMessage {
            id: String::from("1"),
            recipient: String::from("reza.utami596@lapakumah.com"),
            subject: String::from("Verify Your Email"),
            preview: String::from(
                "Hello reza.utami596, https://chat.z.ai/auth/verify_email?token=verify-79a20b&email=reza.utami596%40lapakumah.com&user",
            ),
            body_text: String::from(
                "Hello reza.utami596,\nhttps://chat.z.ai/auth/verify_email?token=verify-79a20b&email=reza.utami596%40lapakumah.com&username=reza.utami596&language=en",
            ),
            ..Default::default()
        };
        msg.enrich();
        assert_eq!(
            msg.zai_verify_link.as_deref(),
            Some("https://chat.z.ai/auth/verify_email?token=verify-79a20b&email=reza.utami596%40lapakumah.com&username=reza.utami596&language=en")
        );
    }
}
