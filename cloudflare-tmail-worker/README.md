# Cloudflare Tmail Worker (Arsitektur Identik `tmailgo.com`)

Worker ini menjalankan **penerima email sementara catch-all (`*@domain`)** langsung di **Cloudflare Email Routing + Cloudflare Workers KV (Gratis)** — arsitektur yang **sama persis** dengan `tmailgo.com` (`route1/2/3.mx.cloudflare.net`), **tanpa Gmail dan tanpa App Password IMAP**.

## Langkah Setup Cepat (3 Menit)

### 1. Sambungkan Domain (Rumahweb / Registrar Lain) ke Cloudflare Gratis
1. Login ke [Cloudflare Dashboard](https://dash.cloudflare.com) → **Add a domain** → masukkan domain Anda (mis. `alamsari.my.id`, `lapakumah.com`) → pilih paket **Free**.
2. Salin 2 **Nameserver Cloudflare** yang diberikan, lalu pasang di menu **Nameservers** domain Anda di Rumahweb.
3. Tunggu status domain di Cloudflare menjadi **Active** (biasanya 5–15 menit).

### 2. Deploy Worker & KV Namespace
**Cara A — Lewat Cloudflare Dashboard (Tanpa Install Apa Pun):**
1. Buka **Workers & Pages** → **Create Worker** → beri nama mis. `zcode-tmail-worker` → klik **Deploy**.
2. Klik **Edit code**, ganti seluruh isinya dengan file `worker.js` ini, lalu klik **Deploy**.
3. Buka **Storage & Databases → KV** → **Create a namespace** dengan nama `TMAIL_KV`.
4. Kembali ke Worker → tab **Settings → Bindings** → tambahkan **KV Namespace**:
   - Variable name: `TMAIL_KV`
   - KV namespace: pilih `TMAIL_KV`
5. Di tab **Settings → Variables and Secrets**, tambahkan:
   - `DOMAINS` = `alamsari.my.id,lapakumah.com`
   - *(Opsional)* `API_KEY` (Secret) = kata sandi rahasia pilihan Anda.

**Cara B — Lewat CLI Wrangler:**
```powershell
npx wrangler login
npx wrangler kv namespace create TMAIL_KV
# tempel id KV ke wrangler.toml
npx wrangler deploy
```

### 3. Aktifkan Email Routing Catch-All ke Worker (Identik `tmailgo.com`)
Pada setiap domain di Cloudflare Dashboard:
1. Buka menu **Email → Email Routing** → klik **Enable Email Routing** (otomatis memasang MX `route1/2/3.mx.cloudflare.net`).
2. Buka tab **Routing rules** → pada bagian **Catch-all address**:
   - Aktifkan toggle **Active**
   - Klik **Edit** → Action: **Send to a Worker** → pilih `zcode-tmail-worker` → **Save**.

### 4. Hubungkan ke ZCode Rotator
1. Buka **Kelola Domain → Server Tmail (Cloudflare)** di ZCode Rotator.
2. Masukkan URL Worker Anda (contoh: `https://zcode-tmail-worker.<subdomain>.workers.dev`) dan `API_KEY` (jika diatur).
3. Klik **Tes & Sinkron** → domain otomatis aktif untuk **Buat Akun Otomatis** maupun tab **Email & OTP**!
