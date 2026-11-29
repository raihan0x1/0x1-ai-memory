# Riset Sumber Primer: Integrasi OpenCode `1.19.6` & Akuntansi Usage/Billing Provider

> **Lingkup & Provenance:** Investigasi dilakukan 29 November 2026 terhadap checkout `0x1-ai-memory` `v0.4.4` (`fc1b925`), biner lokal OpenCode `1.19.6` (`/opt/homebrew/bin/opencode`), definisi TypeScript `@opencode-ai/plugin@1.19.6` (`~/.config/opencode/node_modules/@opencode-ai/plugin/dist/index.d.ts`), `~/.config/opencode/opencode.jsonc`, plugin aktif Orca `~/.config/opencode/plugins/orca-opencode-status.js`, output `opencode debug config`, pembacaan read-only skema & agregat `~/.local/share/opencode/opencode.db` serta `~/.0x1-memory/memory.db`, serta dokumentasi resmi & respons endpoint non-rahasia OpenRouter (`GET https://openrouter.ai/api/v1/key`) dan DeepSeek (`GET https://api.deepseek.com/user/balance`). Zero API key, token, atau isi percakapan pribadi disalin ke dokumen ini.

---

## Ringkasan Eksekutif

1. **Aktivitas OpenCode saat ini hampir seluruhnya tidak tercatat di `0x1-memory`:**
   - Di mesin ini `~/.local/share/opencode/opencode.db` sudah memiliki **6 sesi** (`2026-11-28 13:22:00 UTC` – `2026-11-29 04:20:09 UTC`), **135 pesan**, dan **501 parts**.
   - Di `~/.0x1-memory/memory.db`, jumlah sesi/event/memori untuk `opencode` adalah **0** (`memories` hanya berisi `antigravity: 490`, `claude-code: 226`, `codex: 8`, `mcp: 2`).
   - Penyebabnya: `~/.config/opencode/opencode.jsonc` baru mendaftarkan **Streamable HTTP MCP** (`mcp["0x1-memory"]`). Mode ini bersifat **pull-only** (agent memanggil tool MCP secara eksplisit bila diminta), tanpa lifecycle hooks untuk briefing otomatis, capture prompt/tool/turn-stop, maupun distilasi latar. Bahkan jika OpenCode memanggil `memory_save`, `normalize_client()` (`src/models.rs:L355-380`) melemparnya ke bucket `"mcp"`.
2. **OpenCode `1.19.6` sudah menyediakan sistem plugin hooks penuh yang setara Claude/Codex/Antigravity:**
   - File `.js`/`.ts` yang ditaruh di `~/.config/opencode/plugins/` otomatis dimuat OpenCode tanpa perlu mengedit `opencode.jsonc`, dan mendukung hook `chat.message`, `tool.execute.after`, `event` (`session.created`, `session.idle`/`session.status`, `session.error`, `session.deleted`), `experimental.chat.system.transform`, serta `experimental.session.compacting`.
   - Karena itu, OpenCode bisa menjadi **Client ke-4 kelas satu** (`opencode`) sekaligus bekerja mulus baik saat dijalankan standalone maupun lewat **Orca**.
3. **Data token/USD all-time lokal sudah tersimpan utuh di `usage_ledger`, tinggal diekspos:**
   - `prune_old_raw_events` (`src/db.rs:L897-905`) hanya menghapus `raw_events`, tidak pernah menyentuh `usage_ledger`. Total lokal sejak `2026-11-25 09:57 UTC` (`619` call, `1,376,712` token, `$0.223449` USD) sebenarnya lengkap, tetapi `usage_summary` (`src/db.rs:L1678-1746`) hanya mengagregasi hari UTC berjalan.
4. **Sisa saldo / usage dari sisi provider tergantung kapabilitas API key masing-masing provider:**
   - Verifikasi langsung ke `GET https://openrouter.ai/api/v1/key` berhasil dengan API key standar yang tersimpan: **`usage: $0.460329`** (`usage_monthly: $0.460329`, `usage_daily: $0.001936`, `limit: null`, `limit_remaining: null`). Perbedaan `$0.4603` vs `$0.2234` membuktikan API key OpenRouter yang sama juga dipakai di luar `0x1-memory`. Saldo dompet akun OpenRouter keseluruhan (`/api/v1/credits`) butuh **Management Key**, sedangkan key DeepSeek langsung (`api.deepseek.com/user/balance`) mengembalikan saldo akun tanpa Management Key.

---

## Bagian A — Realitas Integrasi OpenCode `1.19.6`

### A.1 Bukti Runtime DB & Config Lokal

- **MCP Config (`~/.config/opencode/opencode.jsonc` & `opencode debug config`):**
  - OpenCode memakai top-level key `mcp.<name>` (bukan `mcp.servers.<name>` yang dipakai di beberapa tutorial pihak ketiga):
    ```json
    {
      "$schema": "https://opencode.ai/config.json",
      "mcp": {
        "0x1-memory": {
          "type": "remote",
          "url": "http://127.0.0.1:10101/mcp",
          "enabled": true
        }
      }
    }
    ```
  - Output `opencode debug config` mengonfirmasi OpenCode `1.19.6` secara otomatis mengisi `plugin` dari direktori `~/.config/opencode/plugins/` (`"plugin": ["file:///Users/nahiarhd/.config/opencode/plugins/orca-opencode-status.js"]`).

- **Perbandingan Isi Database (`opencode.db` vs `memory.db`, 29 Nov 2026):**

| Sumber DB | Metrik Teramati | Hasil |
| :--- | :--- | :--- |
| `~/.local/share/opencode/opencode.db` | Sesi / Pesan / Parts | **6 sesi**, **135 pesan**, **501 parts** (`2026-11-28 13:22` – `2026-11-29 04:20 UTC`) |
| `~/.0x1-memory/memory.db` (`memories`) | Distribusi `source_client` | `antigravity`: 490, `claude-code`: 226, `codex`: 8, `mcp`: 2, **`opencode`: 0** |
| `~/.0x1-memory/memory.db` (`sessions`) | Distribusi `source_client` × `host` | `antigravity`: 85, `claude-code`: 16 (`NULL`) + 2 (`orca`), `codex`: 4, **`opencode`: 0** |
| `~/.0x1-memory/memory.db` (`raw_events`) | Event terekam | `tool_use`/`tool_error`/`prompt`/`turn_stop`/`recall`/`distill_result` hanya dari `antigravity`, `claude-code`, `codex` (**`opencode`: 0**) |

### A.2 Mengapa Logika & Aktivitas OpenCode Tidak Tercatat Otomatis?

1. **Tidak ada connector & hook handler untuk `opencode`:** `src/connectors.rs`, `src/hooks.rs`, dan `src/db.rs::touch_client_activity` (`L1750-1771`) hanya mengenal `claude-code`, `codex`, dan `antigravity`. Request yang tidak cocok masuk ke `"mcp"` dan tidak pernah menyentuh tabel `client_connections` atau `sessions`.
2. **Tidak ada injeksi otomatis (`SessionStart` / `UserPromptSubmit`):** Tanpa plugin, OpenCode tidak menerima `<session-briefing>` ataupun live prompt recall kecuali user menyuruh OpenCode memanggil `memory_search` lewat MCP.
3. **Tidak ada perekaman turn & distilasi:** Prompt user, tool call (`bash`/`read`/`edit`), error, dan akhir turn (`session.idle`) di OpenCode tidak pernah dikirim ke `/v1/hooks/opencode`, sehingga worker distilasi tidak pernah tahu ada pekerjaan yang selesai di OpenCode.

### A.3 Kapabilitas Plugin Native `@opencode-ai/plugin@1.19.6`

Diverifikasi langsung dari `~/.config/opencode/node_modules/@opencode-ai/plugin/dist/index.d.ts`, `~/.config/opencode/plugins/orca-opencode-status.js`, dan dokumentasi resmi OpenCode (`opencode.ai/docs/plugins`):

- **Bentuk modul plugin (`index.d.ts:L51-56`, `orca-opencode-status.js:L1500-1504`):**
  - OpenCode v2 mengekspor `{ id: "0x1-memory", server: async (input) => hooks }` (dengan `ORCA_OPENCODE_PLUGIN_API === "v1"` fallback ke fungsi langsung).
  - `input` berisi `{ client, project, directory, worktree, serverUrl, $ }`, sehingga `cwd`/`project` tersedia langsung tanpa menebak-nebak.
- **Pemetaan Hook OpenCode ke Pipeline `0x1-ai-memory`:**

| Hook / Event di `@opencode-ai/plugin` (`index.d.ts`) | Padanan Event `0x1-memory` | Fungsi Memori |
| :--- | :--- | :--- |
| `event`: `session.created` (`L175-177`) | `SessionStart` | Registrasi sesi + provenance host (`ORCA_*` bila jalan di dalam Orca) |
| `"experimental.chat.system.transform"` (`L265-270`) | Injeksi konteks (`output.system.push(...)`) | Menyuntikkan working-memory briefing proyek + hasil recall ke system prompt |
| `"chat.message"` (`L187-199`) | `UserPromptSubmit` | Merekam `prompt` ke `raw_events` & menyiapkan recall relevan per turn |
| `"tool.execute.after"` (`L249-258`) | `PostToolUse` | Merekam `tool_use` / error (skip tool milik MCP `0x1-memory` sendiri agar tidak loop) |
| `event`: `session.idle` / `session.status` (`idle`) / `session.error` | `Stop` (`turn_stop`) | Menandai akhir turn agar `distill_session_once` langsung meringkas menjadi memori |
| `"experimental.session.compacting"` (`L283-288`) | `PreCompact` | Menyisipkan ringkasan memori penting ke `output.context.push(...)` sebelum pemadatan konteks |
| `event`: `session.deleted` | `SessionEnd` | Menutup sesi (`ended_at`) |

- **Koeksistensi dengan Orca & T3 Code:**
  - Orca menjalankan plugin `~/.config/opencode/plugins/orca-opencode-status.js` langsung dari folder plugins global dan meneruskan variabel lingkungan `ORCA_AGENT_HOOK_ENDPOINT` / `ORCA_*`. Oleh karena itu, memasang `~/.config/opencode/plugins/0x1-memory.js` otomatis mencakup OpenCode di **terminal standalone**, **TUI/server OpenCode**, dan **Orca** sekaligus.
  - Alternatif pasif membaca `~/.local/share/opencode/opencode.db` (tabel `session`, `message`, `part`, `project`, `workspace`) **tidak disarankan** sebagai jalur utama karena bersifat satu arah (tidak bisa menyuntikkan briefing) dan rentan pecah saat skema SQLite internal OpenCode berubah — pola yang sama dengan temuan T3 Code Q10 di `docs/research/agent-hosts-t3-orca.md`.

### A.4 Rencana Minimal Integrasi OpenCode sebagai Client ke-4

1. Tambah `"opencode"` di `normalize_client()` ([src/models.rs](../../src/models.rs#L355-L380)) dan `touch_client_activity()` ([src/db.rs](../../src/db.rs#L1750-L1771)).
2. Tambah parser event `POST /v1/hooks/opencode` di `src/hooks.rs` (menerima payload dari plugin OpenCode: session start/prompt/tool/idle/end, termasuk deteksi `host=orca` dari env).
3. Tambah connector OpenCode di `src/connectors.rs`:
   - Menulis `mcp["0x1-memory"]` ke `~/.config/opencode/opencode.jsonc` (preserve JSONC komentar/format atau safe backup sebelum edit, tidak menimpa config user lain).
   - Menulis plugin tipis stateless `~/.config/opencode/plugins/0x1-memory.js` (HTTP `fetch` timeout pendek fail-open ke `http://127.0.0.1:<port>/v1/hooks/opencode`, port dibaca atau diupdate saat Re-sync).

---

## Bagian B — Akuntansi Token/USD All-Time & API Saldo Provider

### B.1 Realitas Penyimpanan Lokal (`usage_ledger` vs `usage_summary`)

- **Tabel `usage_ledger` tidak pernah di-prune:**
  - `prune_old_raw_events` ([src/db.rs](../../src/db.rs#L897-L905)) hanya menghapus baris lama pada `raw_events` (`raw_event_retention_days`). Baris pada `usage_ledger` tetap utuh selamanya.
  - `src/llm.rs` ([L221-255](../../src/llm.rs#L221-L255)) khusus untuk `openrouter` mengirim `usage: { include: true }` dan menyimpan `usage.cost` aktual yang dilaporkan OpenRouter ke `estimated_cost_usd`.
- **Gap di `usage_summary` ([src/db.rs](../../src/db.rs#L1678-L1746)):**
  - Query saat ini membatasi `WHERE created_at >= today_utc AND created_at < tomorrow_utc`.
  - Akibatnya [EnginePage.tsx](../../ui/src/pages/EnginePage.tsx#L421-L458), [StreamPage.tsx](../../ui/src/pages/StreamPage.tsx#L601-L625), dan CLI `0x1-memory status` hanya menampilkan angka hari UTC berjalan.
- **Angka All-Time Live di `~/.0x1-memory/memory.db` (`2026-11-25 09:57 UTC` – `2026-11-29 04:29 UTC`):**
  - Total call: **`619`** (`612` `ok` via `openrouter / deepseek/deepseek-v4.1-flash-1017`, `3` `error`, `4` `zero-llm`)
  - Total token: **`1,376,712`** (`1,223,622` input + `153,090` output)
  - Total biaya tercatat lokal: **`$0.223449` USD**

### B.2 Verifikasi Live Endpoint OpenRouter (`GET /api/v1/key`) vs `/api/v1/credits`

Hasil panggilan langsung ke `https://openrouter.ai/api/v1/key` (29 Nov 2026) dengan API key inference yang tersimpan di `settings`:

```json
{
  "usage": 0.460328853,
  "usage_daily": 0.001936101,
  "usage_weekly": 0.460328853,
  "usage_monthly": 0.460328853,
  "byok_usage": 0,
  "limit": null,
  "limit_remaining": null,
  "limit_reset": null,
  "is_free_tier": false,
  "include_byok_in_limit": false
}
```

Temuan penting dari perbandingan live:
1. **Perbedaan `$0.4603` (OpenRouter key) vs `$0.2234` (ledger `0x1-memory`):** Membuktikan API key OpenRouter yang sama digunakan di luar `0x1-memory` (atau sebelum DB saat ini dimulai), sehingga menampilkan angka langsung dari key OpenRouter memberi visibilitas yang tidak bisa didapatkan dari ledger lokal saja.
2. **Sisa limit key vs sisa saldo dompet akun OpenRouter:**
   - Field `limit` & `limit_remaining` di `/api/v1/key` saat ini **`null`** karena API key tersebut tidak diberi batas pengeluaran (spend cap) per-key di dashboard OpenRouter. Jika user memasang credit limit pada API key di OpenRouter, `limit` & `limit_remaining` langsung terisi otomatis.
   - Endpoint `GET https://openrouter.ai/api/v1/credits` (yang mengembalikan `total_credits` dan `total_usage` tingkat akun untuk menghitung sisa saldo top-up dompet) **hanya menerima Management Key** (key inference standar ditolak `403 Forbidden`).

### B.3 Matriks Kapabilitas Cek Saldo & Billing per Provider

| Provider di `0x1-memory` | Token & USD All-Time / 30d / Today (Lokal) | Endpoint Cek Usage / Sisa Saldo Provider dengan API Key Tersimpan | Keterangan / Batasan Resmi |
| :--- | :--- | :--- | :--- |
| **OpenRouter** (`openrouter`) | Ya (`usage.cost` aktual dari respons) | **`GET /api/v1/key`** (pakai inference key standar) | Mengembalikan `usage` (lifetime key), `usage_daily`, `usage_weekly`, `usage_monthly`, `limit`, `limit_remaining`, `limit_reset`. Dompet akun keseluruhan (`/api/v1/credits`) butuh Management Key terpisah. |
| **DeepSeek Direct** (`openai_compatible` / preset DeepSeek) | Ya | **`GET https://api.deepseek.com/user/balance`** (pakai API key standar) | Mengembalikan `is_available` dan `balance_infos[]` berisi `currency`, `total_balance`, `granted_balance`, `topped_up_balance` (berupa string desimal). |
| **Gemini / OpenAI / Anthropic / Groq** | Ya | Tidak tersedia dengan inference key standar | Cek billing/organization usage membutuhkan key Admin/Organization atau Cloud Billing API terpisah; jangan meminta user memasukkan Management/Admin key hanya demi widget dashboard jika belum dibutuhkan. |
| **Ollama / Local `openai_compatible` / `none` / CLI** | Token tercatat (`$0`) | Tidak relevan (`$0`) | Catatan bug temuan audit #9: `openai_compatible` lokal (`127.0.0.1` / `localhost`) saat ini keliru ditagih estimasi harga OpenAI di `src/llm.rs:L252-255`. |

### B.4 Rekomendasi Implementasi Minimal

1. Perluas `UsageSummary` (`src/models.rs` & `src/db.rs::usage_summary`) dengan agregat **30 hari terakhir** dan **All-time** (`all_time_input_tokens`, `all_time_output_tokens`, `all_time_total_tokens`, `all_time_cost_usd`, `all_time_calls`, `last_30d_*`), dan tampilkan di `EnginePage`, `StreamPage`, dan `0x1-memory status`.
2. Tambah endpoint on-demand/cached (~5 menit, non-blocking saat buka halaman) `GET /api/usage/provider-balance`:
   - Jika provider `openrouter`, panggil `GET {base_url}/key` (atau derivasi `/api/v1/key`) -> tampilkan *Key spend (all-time / monthly / daily)* dan *Key limit remaining* (dengan penjelasan jelas jika `limit_remaining == null`, yaitu key belum dipasang limit di OpenRouter dan saldo akun penuh ada di Management Key).
   - Jika `effective_base_url` mengarah ke `api.deepseek.com`, panggil `GET https://api.deepseek.com/user/balance` -> tampilkan `total_balance` + rincian `topped_up_balance` / `granted_balance`.
3. Teruskan `sseUsageTick` ke `EnginePage` agar tabel `Usage ledger` ikut refresh real-time bersama kartu ringkasan, dan satukan format USD dengan satu helper `formatUsd()` agar biaya kecil (`<$0.0001`) tidak tercetak `$0.0000` atau notasi ilmiah `$5.00e-7`.

---

## Daftar Sumber Primer

- `@opencode-ai/plugin@1.19.6`: `~/.config/opencode/node_modules/@opencode-ai/plugin/dist/index.d.ts` (`L51-56`, `L173-300`)
- OpenCode CLI & config lokal: `/opt/homebrew/bin/opencode --version` (`1.19.6`), `opencode debug config`, `~/.config/opencode/opencode.jsonc`, `~/.config/opencode/plugins/orca-opencode-status.js` (`L1-120`, `L1415-1504`), `~/.local/share/opencode/opencode.db`
- Dokumentasi resmi OpenCode Plugins & MCP Servers: `https://opencode.ai/docs/plugins`, `https://opencode.ai/docs/mcp-servers`
- Database & source `0x1-ai-memory` `v0.4.4`: `~/.0x1-memory/memory.db`, [src/db.rs](../../src/db.rs), [src/models.rs](../../src/models.rs), [src/llm.rs](../../src/llm.rs), [ui/src/pages/EnginePage.tsx](../../ui/src/pages/EnginePage.tsx), [ui/src/pages/StreamPage.tsx](../../ui/src/pages/StreamPage.tsx)
- OpenRouter API (verifikasi live + docs): `GET https://openrouter.ai/api/v1/key`, OpenRouter Credits & Key documentation (`openrouter.ai`)
- DeepSeek API docs: `GET https://api.deepseek.com/user/balance`
