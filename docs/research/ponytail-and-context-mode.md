# Riset Sumber Primer: `ponytail` & `context-mode` — Dua Cara Berbeda "Menghemat Konteks" Agent

> **Lingkup & Provenance:** Investigasi dilakukan 11 Desember 2026 terhadap dua repo yang di-*shallow-clone* ke `/tmp` (`git clone --depth 1`), lalu dibaca kode, hook, manifest, dan docs-nya:
>
> - `DietrichGebert/ponytail` @ `14f133a35df6c6e629faaec19135c0aa79d05665` (`main`, commit 11 Des 2026 02:04 +0100, `fix(band): …`), versi paket `5.3.3`.
> - `mksglu/context-mode` @ `46924fac6703d6169e9268184703e59f4b52550b` (`main`, commit 11 Des 2026 03:32 UTC, `docs(readme): …`), versi paket `2.2.12`.
> - Metadata repo via `gh api repos/OWNER/REPO`; registry npm via `npm view`.
> - Bukti lokal: `~/.config/opencode/opencode.jsonc`, `opencode debug config` (OpenCode `1.19.6`), paket terpasang di `~/.cache/opencode/packages/`, npm global (`context-mode@1.0.169`), data `~/.context-mode/`, `~/.config/ponytail/`, serta output runtime `ctx_doctor` & `ctx_stats` dari MCP `context-mode` yang aktif di sesi ini.
> - Tidak ada commit, instalasi, atau perubahan konfigurasi. Tidak ada API key, token, atau isi percakapan pribadi yang disalin ke dokumen ini.
> - Klaim yang tidak bisa dibuktikan dari kode/dokumen first-party ditandai **tidak terverifikasi** beserta apa yang sudah dicek.

---

## Ringkasan Eksekutif

1. **Keduanya bukan produk yang sama kategori.** `ponytail` adalah *satu prompt* (52 baris `SKILL.md`) plus seperangkat adapter agar prompt itu masuk ke system prompt ~17 agent; `context-mode` adalah *plugin runtime* (hook + 9 MCP tool + 1 SQLite FTS5 per project) yang secara aktif memotong output tool dari context window.
2. **`ponytail` tidak punya MCP server sama sekali.** Satu-satunya kode "berat"-nya adalah adapter + hook lifecycle + fitur `band` (akuntansi biaya/token per sesi, Claude Code saja) yang menulis CSV lokal. Pencarian `mcp`/`mcpServers` di seluruh repo hanya menemukan *assertion test* bahwa manifest Grok **tidak** mendaftarkan MCP ([tests/grok-plugin.test.js:16](https://github.com/DietrichGebert/ponytail/blob/main/tests/grok-plugin.test.js#L16)).
3. **`context-mode` mengukur dalam byte, bukan token.** Semua cap (`OUTPUT_CAP` 16.384 B, `REPLACE_TRIGGER_BYTES` 4.096 B, `STATE_BUDGET` 2.048 B) adalah byte; konversi token hanya estimasi `bytes / 4` dengan label "about" ([constants.ts:490](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L490), [constants.ts:527](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L527), [stats.ts:345-350](https://github.com/mksglu/context-mode/blob/main/src/core/tools/stats.ts#L345-L350)). Ini penting: angka "99% lebih hemat" adalah **byte output**, bukan token billing.
4. **Lisensi berbeda jauh.** `ponytail` MIT; `context-mode` **Elastic License 2.0 (ELv2)** — source-available, bukan OSI, dengan larangan menjadikannya hosted/managed service dan larangan menonaktifkan fungsi license key ([LICENSE:18-28](https://github.com/mksglu/context-mode/blob/main/LICENSE#L18-L28), [README.md:686](https://github.com/mksglu/context-mode/blob/main/README.md#L686)).
5. **Di mesin ini keduanya terpasang sebagai plugin OpenCode**, bukan MCP: `opencode.jsonc` mendaftarkan `"plugin": ["context-mode", "@dietrichgebert/ponytail"]`, dan `opencode debug config` mengonfirmasi keduanya resolve (plus `orca-opencode-status.js` dan `0x1-memory.js` sebagai plugin file).
6. **Ada skew versi `context-mode` yang nyata dan berdampak.** Tiga instalasi hidup berdampingan dan berbagi `~/.context-mode`: plugin OpenCode `2.2.12`, plugin Gemini `2.2.7`, dan npm global `1.0.169` (yang melayani `ctx_*` di sesi ini). Karena versi 2.2.12 sudah memigrasi DB ke skema 9, hook 2.2.7 menulis `SCHEMA_STALE: context.db schema is version 9, expected 6`; `hook-errors.log` berisi **6.594 baris**. Hook gagal-open, jadi tidak ada crash — hanya enforcement yang diam-diam hilang.
7. **Untuk `0x1-ai-memory`, overlap sesungguhnya bukan "memory" melainkan "input-side hygiene".** `context-mode` menjaga output tool agar tidak masuk context dan menyimpannya di FTS5 untuk dicari lagi; `0x1-memory` menyimpan memori terkurasi lintas sesi (FTS5 + `sqlite-vec`, RRF `K=20`). Keduanya memakai FTS5+RRF, tetapi memfusikan hal yang berbeda dan menyimpan hal yang berbeda.

---

## 1. Metode, Sumber, dan Batasnya

| Objek | Sumber first-party yang dibaca | Catatan |
| :--- | :--- | :--- |
| `ponytail` | `README.md`, `INSTALL.md`, `AGENTS.md`, `skills/*/SKILL.md`, `commands/*.toml`, `hooks/*.js`, `hooks/band/*`, `.opencode/plugins/ponytail.mjs`, `.claude-plugin/*`, `hooks/claude-codex-hooks.json`, `benchmarks/results/2026-10-07-agentic.md` | 226 file, 24 MB (mayoritas aset gambar) |
| `context-mode` | `README.md`, `docs/how-it-works.md`, `docs/tools.md`, `docs/architecture/**` (ADR 0001–0027), `src/core/**` (141 file TS), `build/manifests.ts` | 881 file, 40 MB |
| Terpasang | `~/.cache/opencode/packages/context-mode@latest/…` → `2.2.12`; `~/.cache/opencode/packages/@dietrichgebert/ponytail@latest/…` → `5.3.3`; npm global `context-mode@1.0.169` | versi dibaca dari `package.json` masing-masing |
| Runtime | `ctx_doctor`, `ctx_stats` (MCP `context-mode`), `opencode debug config` | diambil apa adanya, metodologi internal tool tidak diaudit |

Batas: benchmark kedua proyek **dijalankan sendiri oleh maintainer**; saya tidak mereproduksi benchmark (butuh API key dan ratusan sesi). Angka performa di bawah dilaporkan sebagai klaim first-party + catatan metodologi, bukan hasil verifikasi independen.

### 1.1 Yang benar-benar terpasang di mesin ini

Ini bukti independen dari klaim README — dua proyek ini terpasang di **tiga agent host sekaligus**, dan `context-mode` punya empat versi berbeda yang hidup bersamaan:

| Host | `ponytail` | `context-mode` |
| :--- | :--- | :--- |
| OpenCode `1.19.6` (plugin, `~/.cache/opencode/packages/`) | `5.3.3` | `2.2.12` |
| Claude Code (plugin cache) | `5.3.3` (install 7 Sep 2026, update terakhir 29 Okt 2026) | `2.2.11` (cache juga menyimpan `2.2.4`, `2.2.6`, `2.2.7`, `2.2.8`, `2.2.9`) |
| Gemini CLI (`~/.gemini/config/plugins/`) | `5.3.3` | `2.2.7` (plus `server.bak-2.1.6/`) |
| npm global (`context-mode` MCP) | — | `1.0.169` |

Konsekuensi yang bisa diamati: `~/.context-mode/` menampung **43 database project (113 MB)** dan `hook-errors.log` 6.594 baris (§3.7); `~/.config/ponytail/band/` menampung **134 CSV**; `~/.config/opencode/.ponytail-active` berisi `full`. `~/.claude/settings.json` **tidak** punya `statusLine`, konsisten dengan perilaku hook ponytail yang hanya menyarankan, bukan menulis konfigurasi.

---

## 2. Ponytail — `DietrichGebert/ponytail`

### 2.1 Apa itu

Sebuah *persona prompt*: "lazy senior dev" yang menolak menulis kode yang tidak perlu. README membingkainya sebagai karakter, bukan tools: "You know him. Long ponytail. Oval glasses. … You show him fifty lines; he looks at them, says nothing, and replaces them with one." ([README.md:80-82](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L80-L82)).

Kalimat kuncinya sendiri jujur tentang arsitektur: **"Ponytail is one prompt: `skills/ponytail/SKILL.md`. The compact version … is `AGENTS.md`. Everything else in this repo loads that prompt into different agents."** ([README.md:154](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L154)).

Metadata (11 Des 2026, `gh api`): 208.684 stars, 12.120 forks, 335 open issues, MIT, bahasa utama JavaScript, homepage `https://ponytail.dev`, dibuat 12 Jun 2026 — ~6 bulan sebelum riset ini.

### 2.2 Masalah yang dipecahkan

Bukan masalah context window, melainkan **over-engineering dan biaya output**: agent menambah dependency, abstraksi, opsi, dan file yang tidak diminta. Prompt-nya memaksa urutan keputusan "rung" sebelum menulis kode ([SKILL.md:25-32](https://github.com/DietrichGebert/ponytail/blob/main/skills/ponytail/SKILL.md#L25-L32)):

1. Apakah fitur ini perlu ada? → 2. sudah ada di codebase? → 3. stdlib/platform? → 4. dependency yang sudah terpasang? → 5. bisa satu baris? → 6. baru kode minimum yang bekerja.

Dengan pagar eksplisit: **"Never cut: validation at trust boundaries, error handling that prevents data loss, security, accessibility…"** ([SKILL.md:44](https://github.com/DietrichGebert/ponytail/blob/main/skills/ponytail/SKILL.md#L44), disalin juga di [AGENTS.md:30](https://github.com/DietrichGebert/ponytail/blob/main/AGENTS.md#L30)).

Klaim dampak (benchmark sendiri, 39 task, 5 run, 585 sesi, Opus 5.5, Claude Code CLI 2.1.288, **Bash dimatikan**): LOC −53%, output token −45%, biaya −26%, waktu −41%, dan "98% risky logic ships with a test" vs 68% baseline ([benchmarks/results/2026-10-07-agentic.md:1-10](https://github.com/DietrichGebert/ponytail/blob/main/benchmarks/results/2026-10-07-agentic.md#L1-L10), [README.md:94](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L94)). Batas metodologi diakui sendiri di file itu: hanya Claude Code, hanya Opus 5.5, tanpa shell.

### 2.3 Arsitektur & cara kerja

Tiga lapis, dan tidak ada daemon/DB pusat:

```
paket npm @dietrichgebert/ponytail
├── skills/ponytail/SKILL.md        ← SATU-SATUNYA sumber aturan (52 baris)
├── AGENTS.md                       ← versi ringkas untuk host yang hanya baca rules file
├── hooks/ponytail-instructions.js  ← builder: baca SKILL.md, filter per level (lite/full/ultra)
├── hooks/ponytail-config.js        ← mode flag + config.json + env PONYTAIL_DEFAULT_MODE
├── hooks/ponytail-map.js           ← "codebase map" (regex, git ls-files), di-inject saat SessionStart
├── hooks/ponytail-activate.js      ← SessionStart (Claude/Codex/Copilot/Grok/Cursor)
├── hooks/ponytail-mode-tracker.js  ← UserPromptSubmit: parse "/ponytail lite|full|ultra|off"
├── .opencode/plugins/ponytail.mjs  ← adapter OpenCode (V2 setup() + V1 server())
└── hooks/band/                     ← akuntansi biaya/token (Claude Code saja) + board lokal
```

#### 2.3.1 Injeksi prompt per host

- **OpenCode V2**: `ctx.session.hook('context', addRuleset)` dan `('compaction', addRuleset)`; isinya `event.system.push({type:'text', text: getPonytailInstructions(mode)})` — jadi aturan ditambahkan **setiap turn** dan juga saat compaction ([.opencode/plugins/ponytail.mjs:144-155](https://github.com/DietrichGebert/ponytail/blob/main/.opencode/plugins/ponytail.mjs#L144-L155)). Mode disimpan di `$XDG_CONFIG_HOME/opencode/.ponytail-active` ([.opencode/plugins/ponytail.mjs:31-35](https://github.com/DietrichGebert/ponytail/blob/main/.opencode/plugins/ponytail.mjs#L31-L35)); di mesin ini isinya `full`.
- **OpenCode V1** (yang dipakai OpenCode `1.19.6` di mesin ini): path `server()` memakai `'experimental.chat.system.transform'` dan **menempel** ke elemen `output.system` terakhir, bukan menambah elemen baru ([.opencode/plugins/ponytail.mjs:179-188](https://github.com/DietrichGebert/ponytail/blob/main/.opencode/plugins/ponytail.mjs#L179-L188)). Perbedaan ini relevan untuk prompt caching.
- **Claude Code / Codex / Copilot / Grok / Cursor**: tiga hook didaftarkan di manifest plugin — `SessionStart` (matcher `startup|resume|clear|compact`), `SubagentStart`, `UserPromptSubmit`, semuanya `node -e "…require(CLAUDE_PLUGIN_ROOT + argv[1])"` dengan `timeout: 15` ([hooks/claude-codex-hooks.json:1-40](https://github.com/DietrichGebert/ponytail/blob/main/hooks/claude-codex-hooks.json#L1-L40)).
- **Bentuk output per host berbeda dan di-*branch* di kode**: Copilot membaca `additionalContext`; Codex **tidak boleh** memakai `systemMessage` karena tampil sebagai warning kuning ([hooks/ponytail-runtime.js:105-128](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-runtime.js#L105-L128)).

#### 2.3.2 Filter level, bukan tiga prompt berbeda

`filterSkillBodyForMode()` membaca `SKILL.md` lalu membuang baris tabel level dan contoh `- lite: "…"` yang tidak aktif. Menariknya ada bug-fix eksplisit di komentar: contoh harus mengandung tanda kutip, kalau tidak bullet aturan biasa yang kebetulan diawali kata mode akan ikut terhapus ([hooks/ponytail-instructions.js:11-41](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-instructions.js#L11-L41)).

#### 2.3.3 "Codebase map" — mekanisme "reuse first" agar tidak perlu search

Saat `SessionStart`, jika `PONYTAIL_MAP != 0`, hook menjalankan `ponytail-map.js` dengan timeout **3.000 ms** dan `maxBuffer` 64 KB; kegagalan diabaikan ("fail open") ([hooks/ponytail-activate.js:63-71](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-activate.js#L63-L71)). Map-nya: `git ls-files` (timeout 3 s, buffer 64 MiB) atau directory walk, lalu regex per bahasa untuk nama fungsi/class/export, dibatasi `PONYTAIL_MAP_CHARS` default **2.000 karakter** ([hooks/ponytail-map.js:16-35](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-map.js#L16-L35)). Penulisnya sendiri menandai batasnya: `// ponytail: regex, not a parser. Misses nested or dynamic definitions` ([hooks/ponytail-map.js:9-10](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-map.js#L9-L10)).

#### 2.3.4 `band` — akuntansi biaya/token (hanya Claude Code)

Ini bagian yang paling relevan untuk `0x1-memory`, dan paling mudah salah dipahami: **band bukan context manager, ia metering.**

- UI band didaftarkan lewat manifest terpisah `hooks/claude-band.json` → `{"hooks": {}, "modules": ["./band/register.tsx"]}` ([hooks/claude-band.json:1-5](https://github.com/DietrichGebert/ponytail/blob/main/hooks/claude-band.json#L1-L5)). README mensyaratkan **Claude Code 2.1.290+** dan menyebut band tidak muncul di panel VS Code, cloud session, atau `claude -p` ([README.md:130](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L130)).
- Sumber angka: objek `usage` di transcript Claude Code — `input_tokens`, `output_tokens`, `cache_read_input_tokens`, `cache_creation_input_tokens` ([hooks/band/metrics.ts:125-131](https://github.com/DietrichGebert/ponytail/blob/main/hooks/band/metrics.ts#L125-L131)).
- Harga: tabel hard-coded USD per juta token, `[input, cache-write 5m, cache-write 1h, cache-read, output]`, dikomentari "checked 2026-10-17" dan **model yang tidak ada di tabel tidak diberi estimasi** — "an empty cost beats a guessed one" ([hooks/ponytail-band-import.js:18-41](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-band-import.js#L18-L41)).
- Penyimpanan: CSV per project di `~/.config/ponytail/band/<project>.csv` dengan header `key,started,project,name,cost_usd,turns,agent_minutes,tokens_total,tokens_output,reuse_pct,reused,new,callers_open,tests,level,model,import_usage` ([hooks/band/metrics.ts:284](https://github.com/DietrichGebert/ponytail/blob/main/hooks/band/metrics.ts#L284)). Di mesin ini ada **134 file CSV**; contoh baris nyata: `5.19,1,14.2,11988584,66244,…,claude-opus-5-5` untuk project `0x1-ai-memory`.
- "Reuse %" dihitung dari kode: ambil baris yang **ditambahkan** (`addedLines`), cari pemanggilan nama fungsi yang **sudah ada** di repo (via `git grep`), kecualikan nama generik seperti `main/init/get/set` ([hooks/band/metrics.ts:14-63](https://github.com/DietrichGebert/ponytail/blob/main/hooks/band/metrics.ts#L14-L63)).
- Webhook opsional: hanya HTTPS (http hanya untuk board lokal), token dikirim sebagai Bearer, dan `sendNames` **default `false`** sehingga nama task tidak ikut ([hooks/band/metrics.ts:306-317](https://github.com/DietrichGebert/ponytail/blob/main/hooks/band/metrics.ts#L306-L317), [.claude-plugin/plugin.json:14-39](https://github.com/DietrichGebert/ponytail/blob/main/.claude-plugin/plugin.json#L14-L39)).

### 2.4 Instalasi & pemakaian

| Host | Perintah | Sumber |
| :--- | :--- | :--- |
| Claude Code | `/plugin marketplace add DietrichGebert/ponytail` lalu `/plugin install ponytail@ponytail` | [README.md:158-165](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L158-L165) |
| Codex | `codex plugin marketplace add …` / `codex plugin add ponytail@ponytail`, lalu trust 2 hook di `/hooks` | [README.md:167-174](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L167-L174) |
| OpenCode | `opencode plugin add @dietrichgebert/ponytail` atau `"plugins": ["@dietrichgebert/ponytail"]` | [INSTALL.md:72-98](https://github.com/DietrichGebert/ponytail/blob/main/INSTALL.md#L72-L98) |
| Gemini/Qwen | `gemini extensions install https://github.com/DietrichGebert/ponytail` | [INSTALL.md:98-108](https://github.com/DietrichGebert/ponytail/blob/main/INSTALL.md#L98-L108) |
| Agent lain | copy `AGENTS.md` ke project, atau skills-only | [README.md:176](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L176) |

`INSTALL.md` punya **17 bagian host eksplisit** + "Other agents (rules file only)" + Settings/Skills CLI/Uninstall (21 heading `##`). Badge README menulis "works with 20 agents" ([README.md:22](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L22)); angka 20 tidak saya rekonsiliasi satu per satu — **tidak terverifikasi**.

Pemakaian: aktif otomatis tiap sesi; level via `/ponytail lite|full|ultra|off`, default `full`, bisa diubah lewat `~/.config/ponytail/config.json` atau env `PONYTAIL_DEFAULT_MODE` ([README.md:202](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L202), [hooks/ponytail-config.js:4-18](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-config.js#L4-L18)). Di mesin ini `config.json` = `{"defaultMode": "full"}`.

### 2.5 Perintah / skill — dan tidak ada MCP

Enam skill+command: `ponytail` (level), `ponytail-review` (review diff + kode di sekitarnya), `ponytail-audit` (seluruh repo, ranking), `ponytail-debt` (panen komentar `shortcut:`), `ponytail-gain` (tampilkan angka benchmark), `ponytail-help` ([README.md:186-195](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L186-L195), [skills/](https://github.com/DietrichGebert/ponytail/tree/main/skills)).

**Tidak ada MCP server, tidak ada API, tidak ada database.** Interaksi hanya: (a) teks yang masuk system prompt, (b) file flag mode, (c) CSV band. Ini penting untuk perbandingan: `ponytail` tidak bisa "dipanggil" oleh agent lain.

### 2.6 Batasan & risiko

| Risiko | Bukti / alasan | Tingkat |
| :--- | :--- | :--- |
| **Prompt-only, tanpa enforcement** | Semua aturan berupa teks; tidak ada hook yang memblokir tulisan berlebihan. Kepatuhan sepenuhnya pada model | Tinggi (sifat desain) |
| **Benchmark self-reported, satu model/host** | 39 task, Opus 5.5, Claude Code, Bash dimatikan ([benchmarks/…/2026-10-07-agentic.md:1-10](https://github.com/DietrichGebert/ponytail/blob/main/benchmarks/results/2026-10-07-agentic.md#L1-L10)) | Sedang |
| **Tabel harga bisa basi** | Hard-coded, dicek 2026-10-17; model baru → cost kosong, bukan salah ([band-import.js:18-22](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-band-import.js#L18-L22)) | Sedang (hanya band) |
| **Band bergantung API plugin Claude Code** | `modules` di manifest + `register.tsx`; butuh versi host tertentu. Saya tidak menguji API ini di luar kode+README → **tidak terverifikasi** | Sedang |
| **Injeksi tiap turn menambah prompt tetap** | ±52 baris aturan + map ≤2.000 char per turn, tiap sesi. Biaya token positif dan konstan | Rendah–sedang |
| **Hook membaca `settings.json` & menjalankan `git ls-files`** | [ponytail-activate.js:74-90](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-activate.js#L74-L90), [ponytail-map.js:42](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-map.js#L42) | Rendah |
| **Webhook opsional = data keluar** | Default kosong; `sendNames` default `false`; hanya HTTPS ([metrics.ts:306-317](https://github.com/DietrichGebert/ponytail/blob/main/hooks/band/metrics.ts#L306-L317)) | Rendah |
| **Supply-chain** | README memperingatkan hanya install dari repo/npm resmi dan "never ships `.exe` or `.dll`" ([README.md:182](https://github.com/DietrichGebert/ponytail/blob/main/README.md#L182)). Saya verifikasi: `find` untuk `*.exe`/`*.dll` = **0 file** | Rendah |

Catatan positif yang terverifikasi: hook **tidak menulis** `settings.json`; ia hanya mencetak saran `statusLine` ke context ([hooks/ponytail-activate.js:93-161](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-activate.js#L93-L161)). Dan repo ini *dogfooding* aturannya sendiri: 11 komentar `shortcut: <limit>, <when to upgrade>` tersebar di `hooks/`.

---

## 3. context-mode — `mksglu/context-mode`

### 3.1 Apa itu

Plugin lokal yang **memindahkan output tool keluar dari context window**, menyimpannya di SQLite FTS5, dan mengembalikan hanya bagian yang relevan. Tagline resmi: "A free, local plugin for 11 coding agents. It keeps tool output out of your agent's context window…" ([README.md:3](https://github.com/mksglu/context-mode/blob/main/README.md#L3)).

Metadata (11 Des 2026, `gh api`): 36.011 stars, 2.455 forks, **13 open issues**, license `NOASSERTION` di GitHub tetapi `Elastic-2.0` di `package.json` dan `LICENSE`, bahasa utama JavaScript, homepage `https://contextmode.ai`, dibuat 23 Feb 2026.

Tiga bagian, semuanya lokal ([docs/how-it-works.md:131-135](https://github.com/mksglu/context-mode/blob/main/docs/how-it-works.md#L131-L135)):
1. **Hooks** — skrip yang dijalankan host sebelum/sesudah tool call.
2. **MCP server** — 9 tool `ctx_*`.
3. **Satu SQLite DB per project** — `~/.context-mode/projects/<projectKey>/context.db`.

### 3.2 Masalah yang dipecahkan

Context window agent dipenuhi output mentah: `cat` file besar, log install, halaman web, hasil grep. Setiap byte itu dibayar sebagai token input dan mendorong compaction lebih cepat. `context-mode` mencoba tiga hal sekaligus: (a) **mencegah** output besar masuk, (b) **menyimpan** isinya agar tetap bisa dicari, (c) **memulihkan** posisi sesi setelah compaction.

### 3.3 Arsitektur & data flow

```
agent minta sesuatu
      │
      ▼
[PreToolUse hook] ──deny (Read > 16.384 B, user policy, curl/WebFetch)──► agent dapat pesan + call pengganti
      │ allow
      ▼
tool call jalan (tool host, atau ctx_execute/ctx_batch di sandbox)
      │
      ▼
[PostToolUse hook / MCP handler]
      ├── output ≤ 4.096 B ──► diteruskan apa adanya
      └── output > 4.096 B ──► di-chunk + di-index ke FTS5
                                └─► agent melihat potongan terbaik (≤96 B) + satu baris ctx_search
```
(Redrawn dari [docs/how-it-works.md:80-98](https://github.com/mksglu/context-mode/blob/main/docs/how-it-works.md#L80-L98).)

#### 3.3.1 Konstanta = kontrak

Semua angka ada di satu file, `src/core/contracts/constants.ts`, dengan komentar keputusan di belakangnya — pola yang memudahkan audit:

| Konstanta | Nilai | Arti | Baris |
| :--- | ---: | :--- | :--- |
| `OUTPUT_CAP` | 16.384 B | cap balasan tool **dan** ambang deny `Read` penuh | [L15](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L15) |
| `EXEC_PREVIEW_BYTES` | 4.096 B | preview saat output `ctx_execute` tidak muat | [L18](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L18) |
| `STATE_BUDGET` / `RESUME_CAP` | 2.048 B | blok state pasca-compaction | [L19-20](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L19-L20) |
| `REPLACE_TRIGGER_BYTES` | 4.096 B | ambang PostToolUse mulai mengganti output | [L33](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L33) |
| `REPLACE_RETURN_BYTES` | 96 B | total byte chunk yang dikembalikan | [L43](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L43) |
| `REPLACE_CHUNK_BYTES` | 48 B | ukuran satu chunk utuh | [L46](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L46) |
| `MAX_CHUNK_BYTES` | 4.096 B | chunk maksimum saat indexing | [L98](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L98) |
| `EXEC_TIMEOUT_MS` | 600.000 ms | default **dan** maksimum | [L142](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L142) |
| `RRF_K` | 60 | konstanta RRF | [L136](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L136) |
| `SCHEMA_VERSION` | 9 | `PRAGMA user_version` | [L183](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L183) |
| `NODE_MIN` | 24.15.0 | Node minimum (butuh `node:sqlite`) | [L229](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L229) |
| `STATS_BYTES_PER_TOKEN` | 4 | estimasi token, bukan tokenizer | [L490](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L490) |

Catatan desain yang terdokumentasi: ambang `REPLACE_TRIGGER_BYTES` dipilih dari bench 602 file/28.390 call — 4.096 hemat 41,99%, 6.144 hemat 30,89%, 8.192 hemat 23,34%, dan nilainya **konstan** (env lama `CTX_REPLACE_TRIGGER_BYTES` sudah tidak dibaca) ([constants.ts:26-34](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L26-L34)).

#### 3.3.2 PreToolUse: deny yang memberi jalan keluar

Urutan tetap: user deny list → WebFetch → curl/wget/HTTP inline/build → `Read` penuh > `OUTPUT_CAP` → shell dump satu file (`cat`, `tail`) ([src/core/policy/decide.ts:1-6](https://github.com/mksglu/context-mode/blob/main/src/core/policy/decide.ts#L1-L6), [README.md:453](https://github.com/mksglu/context-mode/blob/main/README.md#L453)). `Read` dengan range (`offset`/`limit`) **lolos** — itu jendela pilihan user, bukan dump ([constants.ts:35-38](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L35-L38)). Pesan deny menyebut angka ukuran sebenarnya dan call `ctx_execute` yang harus dipakai.

#### 3.3.3 Sandbox / "Code Mode"

`ctx_execute` menulis skrip ke temp folder dan menjalankan runtime (shell, PowerShell, JS/TS, Python, Ruby, Go, Rust, Perl…) sebagai child process di direktori project, dari argument list (bukan shell string), dan hanya `stdout` yang kembali — dipotong **code-point safe** lewat `StringDecoder` ([src/core/sandbox/cap.ts:5-13](https://github.com/mksglu/context-mode/blob/main/src/core/sandbox/cap.ts#L5-L13)). Timeout membunuh seluruh process group (`taskkill /F /T` di Windows). Environment diwarisi **minus** variabel preload seperti `NODE_OPTIONS` ([docs/how-it-works.md:143](https://github.com/mksglu/context-mode/blob/main/docs/how-it-works.md#L143)).

Penting dan jujur dari README: **"Here 'sandbox' means the output stays in the sandbox and out of the context."** Kode berjalan sebagai user Anda, dengan file, network, dan environment Anda ([README.md:600](https://github.com/mksglu/context-mode/blob/main/README.md#L600)).

#### 3.3.4 PostToolUse: "run, then replace"

Output host tool > 4.096 B di-index utuh, lalu yang dikembalikan ke model adalah chunk utuh terbaik (≤48 B masing-masing, total ≤96 B) plus satu baris perintah. Baris itu sendiri adalah desain terkontrol byte — komentarnya mencatat setiap revisi agar **panjang byte tidak berubah** saat teksnya diperbaiki ([constants.ts:47-67](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L47-L67)). Untuk subagent yang tidak bisa memanggil `ctx_*`, ada varian `SUBAGENT_HANDLE_LINE` yang menyebut `Read` + offset/limit ([constants.ts:68-74](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L68-L74)).

#### 3.3.5 Storage & index

`node:sqlite` bawaan Node (tanpa dependency native), WAL, `busy_timeout` 5.000 ms, DB baru dibangun di nama temp lalu di-*publish* atomik ([src/core/store/schema.ts:9-15](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L9-L15)). Skema (versi 9, migrasi bertahap v1→v9):

- `events` — jurnal satu baris per tool call: `session_id, worktree, agent, kind ('prompt','edit','cmd','toolerr','index','cost','decision'), tool, path, exit_code, bytes, sandbox_bytes, returned_bytes, created_at…` ([schema.ts:29-47](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L29-L47)).
- `sources` + `chunks` (FTS5) — konten, `tokenize = 'porter unicode61 remove_diacritics 2'` ([schema.ts:21](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L21), [L66-74](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L66-L74)).
- `chunks_tri` — FTS5 **trigram** (contentless) untuk path, identifier, dan potongan kata; plus `chunks_vocab` untuk koreksi typo ([schema.ts:112-121](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L112-L121)).
- `line_units` — unit baris untuk recall pasca-compaction ([schema.ts:125-133](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L125-L133)).

#### 3.3.6 Search: dua tabel, satu RRF

`ctx_search` menjalankan BM25 di tabel porter **dan** trigram, lalu memfusikan dengan Reciprocal Rank Fusion: skor `1/(RRF_K + rank)` dengan `RRF_K = 60` ([src/core/store/fts.ts:394-401](https://github.com/mksglu/context-mode/blob/main/src/core/store/fts.ts#L394-L401)). RRF hanya dipakai untuk scope `project`; scope `session`/`worktree` mengurutkan langsung dengan `-bm25` "so their statement skips the two window sorts over every match (same rows, same order, about 35% less SQL time)" ([fts.ts:36-39](https://github.com/mksglu/context-mode/blob/main/src/core/store/fts.ts#L36-L39)). Scope default `worktree`; snippet ≤800 B, atau blok kode utuh ≤2.048 B ([constants.ts:103-104](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L103-L104)).

#### 3.3.7 "Memory" di context-mode = file memory milik host

Ini pembeda penting vs `0x1-memory`. `context-mode` **tidak** menyimpan memori terkurasi. Ia membaca `CLAUDE.md`, `CLAUDE.local.md`, `.claude/CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, `QWEN.md`, `.github/copilot-instructions.md`, dan `.kiro/steering/*.md` dari worktree saat query, lalu mencampurnya ke hasil sebagai baris berlabel `memory <file> #<n>` ([src/core/index/auto-memory.ts:13-28](https://github.com/mksglu/context-mode/blob/main/src/core/index/auto-memory.ts#L13-L28), [constants.ts:100-101](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L100-L101)). Komentarnya eksplisit: "the store never sees a host path and user memory files are never written to context.db" ([auto-memory.ts:1-4](https://github.com/mksglu/context-mode/blob/main/src/core/index/auto-memory.ts#L1-L4)). Memori lintas sesi/mesin adalah fitur **Gateway** berbayar, bukan plugin ([README.md:605-612](https://github.com/mksglu/context-mode/blob/main/README.md#L605-L612)).

#### 3.3.8 Akuntansi token: byte, bukan token

`ctx_stats` menjumlahkan `sandbox_bytes` (yang diproduksi) dan `returned_bytes` (yang masuk context), lalu menampilkan `bytes`, persentase, dan **estimasi** token `bytes / 4` terhadap "a 200K window" ([src/core/tools/stats.ts:337-350](https://github.com/mksglu/context-mode/blob/main/src/core/tools/stats.ts#L337-L350)). Tidak ada tokenizer, tidak ada harga, tidak ada USD — beda mendasar dengan `band` ponytail dan dengan `usage_ledger` `0x1-memory`.

#### 3.3.9 Compaction & resume

Hook mencatat prompt, edit, command, tool error, index, cost, dan decision ke `events`. Setelah compaction, blok ≤2.048 B dibangun dari baris ber-skor tertinggi — bobot `toolerr 900 > decision 700 > prompt 500 > edit 400 > index 200`, dengan decay half-life 4 turn dan tabel decay 128 entri yang di-*check in* ([constants.ts:116-134](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L116-L134)). Tidak ada baris yang dipotong setengah: yang tidak muat menjadi pointer `ctx_resume(seq)` ([docs/how-it-works.md:70-76](https://github.com/mksglu/context-mode/blob/main/docs/how-it-works.md#L70-L76)).

#### 3.3.10 Sebelas adapter, satu tabel kontrak

`ADAPTERS` di `src/adapters/table.ts` mendefinisikan per host: `installMode`, `projectSource`, `toolNamePrefix`, `nativeTools`, `eventMap`, `compactDelivery`, `denyChannel` ([src/adapters/table.ts:30-37](https://github.com/mksglu/context-mode/blob/main/src/adapters/table.ts#L30-L37)).

| Host | `installMode` | Catatan |
| :--- | :--- | :--- |
| Claude Code | `marketplace` | hook dari paket, project dari `env:CLAUDE_PROJECT_DIR` |
| Codex | `config-mcp` | `--agent` + cwd |
| Gemini, Qwen | `extension` | nama event beda (`BeforeTool`/`AfterTool`) |
| Copilot CLI | `plugin` | `~/.copilot/hooks/context-mode.json` |
| VS Code | `mcp-entry` | project dari `workspaceFolder` |
| Kiro, ZCode | `mcp-entry` / `hooks+mcp` | ZCode compact "unverified" menurut docs |
| Pi, OpenCode, OMP | `in-process` | plugin di dalam agent, **tanpa** hop MCP ([src/entries/opencode.ts:1-3](https://github.com/mksglu/context-mode/blob/main/src/entries/opencode.ts#L1-L3)) |

Konfigurasi hook Claude Code **tidak ada di source tree** (`hooks/` hanya berisi `hooks.json` dan `qwen.json`); file seperti `hooks/claude-code.json` di-*generate* saat build dari tabel adapter — `generateManifests(outDir, version)` di [build/build.mjs:313](https://github.com/mksglu/context-mode/blob/main/build/build.mjs#L313). Ini bukan bug, tapi penting saat mengaudit repo.

### 3.4 MCP tools

Sembilan tool, urutan tetap `TOOL_ORDER` ([constants.ts:5](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L5), [docs/tools.md:6-16](https://github.com/mksglu/context-mode/blob/main/docs/tools.md#L6-L16)):

| Tool | Input utama | Fungsi |
| :--- | :--- | :--- |
| `ctx_execute` | `language, code, file?, intent?, timeoutMs?, background?, summary?` | jalankan kode/command di sandbox; hanya stdout (≤16.384 B) |
| `ctx_batch` | `commands[], queries[]` | jalankan banyak command, index, lalu search dalam satu call |
| `ctx_index` | `path?, content?, url?, source?` | index file/folder/teks/URL ke DB project |
| `ctx_search` | `queries[], scope?, source?, offset?, sort?, after?` | cari index; 5 hit per balasan, `More:` untuk halaman berikut |
| `ctx_resume` | `session?, seq?` | blok state (≤2.048 B) atau satu baris penuh |
| `ctx_stats` | — | berapa banyak output tidak masuk context |
| `ctx_doctor` | — | cek instalasi D1–D11 (read-only) |
| `ctx_upgrade` | `mode?, confirmDelete?` | install/upgrade/uninstall |
| `ctx_purge` | `session?, source?, project?` | hapus data index |

Ketiga tool terakhir juga tersedia sebagai skill (`skills/ctx-doctor`, `ctx-stats`, `ctx-upgrade`).

### 3.5 Instalasi & pemakaian

Butuh **Node ≥ 24.15.0** (untuk `node:sqlite`), di Windows butuh Git Bash ([README.md:56](https://github.com/mksglu/context-mode/blob/main/README.md#L56)). Per host: Claude Code marketplace plugin, Codex lewat entry MCP + `context-mode setup`, OpenCode lewat plugin npm, dst. ([README.md:50-72](https://github.com/mksglu/context-mode/blob/main/README.md#L50-L72), [docs/install/](https://github.com/mksglu/context-mode/tree/main/docs/install)).

Perintah CLI: `context-mode install|upgrade|doctor|uninstall` (bin `cli.mjs`, [package.json](https://github.com/mksglu/context-mode/blob/main/package.json)). Di dalam agent: `/ctx-stats`, `/ctx-doctor`, `/ctx-upgrade` ([README.md:583](https://github.com/mksglu/context-mode/blob/main/README.md#L583)).

Pemakaian sehari-hari praktis tanpa perintah: hook bekerja otomatis, dan agent memanggil `ctx_*` ketika sebuah output terlalu besar atau ketika ia butuh mencari sesuatu yang sudah lewat.

### 3.6 Batasan & risiko

| Risiko | Bukti | Catatan |
| :--- | :--- | :--- |
| **Bukan lisensi OSI** | ELv2: larangan hosted/managed service, larangan mengubah license-key, larangan menghapus notice ([LICENSE:18-28](https://github.com/mksglu/context-mode/blob/main/LICENSE#L18-L28)) | Untuk pemakaian internal, README menyatakan bebas dipakai di kantor |
| **Model bisnis: plugin gratis + Gateway berbayar** | Gateway = layanan hosted terpisah dengan akun & langganan; semua permintaan lewat server mereka bila diaktifkan ([README.md:605-612](https://github.com/mksglu/context-mode/blob/main/README.md#L605-L612)) | Risiko strategis, bukan teknis |
| **"Sandbox" bukan batas keamanan** | Dinyatakan sendiri: kode berjalan sebagai user, dengan network & file Anda ([README.md:600](https://github.com/mksglu/context-mode/blob/main/README.md#L600)) | Jangan matikan permission prompt agent |
| **Output bisa "hilang" dari mata model** | By design: >4.096 B diganti ≤96 B + pointer. Pull-back butuh `ctx_search`/`ctx_resume` yang benar-benar dipanggil | Risiko kualitas jawaban jika model malas mencari |
| **Hook bisa fail-open diam-diam** | Semua error → allow + satu baris log ([src/core/hooks/dispatch.ts:1-4](https://github.com/mksglu/context-mode/blob/main/src/core/hooks/dispatch.ts#L1-L4)) | Aman untuk uptime, buruk untuk observability |
| **Node 24.15+** | `NODE_MIN` ([constants.ts:229](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L229)) | Menyulitkan di lingkungan lama |
| **Pertumbuhan storage** | 1 DB per project. Di mesin ini: **43 DB, 113 MB** total, terbesar 29 MB | Perlu `ctx_purge`/cleanup berkala |
| **Skew versi → error hook** | Lihat §3.7 | Nyata di mesin ini |
| **Bus factor** | "The maintainer writes every change" ([README.md:697](https://github.com/mksglu/context-mode/blob/main/README.md#L697)) | 13 open issues menandakan triage ketat, bukan tentu sehat |

### 3.7 Bukti runtime di mesin ini (penting)

`ctx_doctor` (v1.0.169) melaporkan: 8/11 runtime tersedia (javascript, shell, typescript, python, ruby, go, rust, perl), performa `FAST (Bun)`, `FTS5 / SQLite: PASS — native module works`, dan satu `WARN`: hook Antigravity CLI tidak lengkap (PreToolUse/PostToolUse hilang) sehingga "bounded routing enforcement and session capture are degraded".

`ctx_stats` (v1.0.169) melaporkan: 111 sesi Codex CLI, 4,3K event, **36,2 MB** output dijauhkan dari context, "~$5.49 saved lifetime", 128 preferensi di 10 project, dan `1.0 KB entered context | 0 tokens saved` untuk sesi ini. Metodologi `$` ini **tidak dijelaskan di kode v2** dan v1 tidak saya audit → **tidak terverifikasi**.

**Skew versi (temuan konkret).** Ada **tiga instalasi** `context-mode` di mesin ini, dan semuanya berbagi direktori data yang sama `~/.context-mode`:

| Instalasi | Versi | Bukti |
| :--- | :--- | :--- |
| Plugin OpenCode (paket di cache) | `2.2.12` | `~/.cache/opencode/packages/context-mode@latest/node_modules/context-mode/package.json` |
| Plugin Gemini (`.../server/`) | `2.2.7` (+ `server.bak-2.1.6/`) | `~/.gemini/config/plugins/context-mode/server/package.json` |
| MCP global yang melayani `ctx_*` di sesi ini | `1.0.169` | `npm ls -g`; `ctx_doctor` mencetak `Version: v1.0.169` |
| Skema DB di disk | `9` | `~/.context-mode/projects/*/context.db`; `SCHEMA_VERSION = 9` ([constants.ts:183](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L183)) |
| Skema yang diharapkan hook Gemini | `6` | log: `SCHEMA_STALE: context.db schema is version 9, expected 6` |
| Baris di `~/.context-mode/hook-errors.log` | **6.594** | `wc -l`; ukuran 6,2 MB |

Yang menulis error adalah `~/.gemini/config/plugins/context-mode/server/hook.mjs`, sementara DB sudah dimigrasi ke skema 9 oleh versi yang lebih baru. Perhatikan: string `v1.0.169` yang muncul di bundle itu **bukan versinya**, melainkan komentar provenance (`source:"v1.0.169:src/adapters/client-map.ts"`) — jadi skew-nya antar-versi v2 (2.2.7 vs 2.2.12), bukan v1 vs v2. Atribusi versi ini adalah **indikasi kuat, bukan kepastian**: bundle-nya diminifikasi sehingga konstanta skema yang diharapkan tidak bisa dibaca langsung. Yang pasti: hook di path itu menulis `expected 6` sementara DB di disk `9`, hook gagal, fail-open, dan hanya meninggalkan baris log.

Selain itu `ctx_doctor` v1.0.169 menyuruh `agy plugin install …/configs/antigravity-cli`; direktori `configs/` **tidak ada** di tree v2 (yang punya `docs/install/`), tetapi ada di instalasi global v1. Jadi pesan perbaikan itu tidak lagi menunjuk ke struktur repo saat ini — bukti dokumentasi/pesan yang tertinggal, bukan bug fungsional.

---

## 4. Perbandingan Singkat

| Dimensi | `ponytail` | `context-mode` |
| :--- | :--- | :--- |
| Kategori | Prompt/persona + adapter | Runtime plugin (hook + MCP) |
| Masalah utama | Kode & biaya berlebih (output side) | Output tool memenuhi context (input side) |
| Mekanisme inti | Injeksi teks ke system prompt tiap turn | Deny → sandbox → index → replace |
| MCP | **Tidak ada** | 9 tool `ctx_*` |
| Storage | CSV band (`~/.config/ponytail/band/`) + file flag mode | 1 `context.db` (SQLite FTS5, WAL) per project |
| Index/pencarian | `git grep` + regex map ≤2.000 char | FTS5 porter + trigram, BM25 + RRF (`K=60`) |
| Akuntansi | **Cost USD + token** dari transcript Claude (tabel harga hard-coded) | **Byte** + estimasi token (`/4`) |
| Enforcement | Tidak ada (teks saja) | Ya (deny tool call, rewrite output) |
| Host | ~17 jalur instalasi, tanpa runtime bersama | 11 adapter, dengan tabel kontrak |
| Lisensi | MIT | Elastic-2.0 |
| Ukuran | 1 prompt 52 baris + ~4.000 baris hook/band | 141 file TS di `src/`, ~1,6 MB |
| Risiko utama | Model mengabaikan prompt; benchmark self-reported | Output tersembunyi; lisensi; storage; skew versi |

Titik temu yang mudah salah dibaca: keduanya "menghemat token", tetapi `ponytail` mengurangi **apa yang ditulis model**, sedangkan `context-mode` mengurangi **apa yang dibaca model**. Keduanya bisa dipakai bersamaan tanpa konflik mekanis — dan di mesin ini memang begitu (`plugin` OpenCode memuat keduanya).

---

## 5. Relevansi untuk `0x1-ai-memory`

### 5.1 Overlap nyata: `context-mode` vs recall `0x1-memory`

| Aspek | `context-mode` | `0x1-memory` |
| :--- | :--- | :--- |
| Unit yang disimpan | Output tool mentah (chunk teks) | Memori terkurasi (title, summary, content, tags, files, type, status) |
| Index | FTS5 porter + trigram | FTS5 `unicode61` + `sqlite-vec` `float[384]` ([docs/ARCHITECTURE.md:77-79](../../docs/ARCHITECTURE.md#L77-L79)) |
| Fusion | RRF `K=60` atas dua daftar BM25 | RRF `K=20` atas BM25 + KNN ([docs/ARCHITECTURE.md:79](../../docs/ARCHITECTURE.md#L79)) |
| Scope | session / worktree / project | project / type / client |
| "Memory" | File `CLAUDE.md`/`AGENTS.md` dibaca live, tidak disimpan | Disimpan, punya lineage (`supersedes`), status, dan timeline |
| Tujuan | Mencegah context penuh dalam satu sesi | Membawa pengetahuan lintas sesi & lintas agent |
| Biaya LLM | Nol (tidak ada LLM) | Distilasi memakai LLM, dengan cap token & USD ([docs/ARCHITECTURE.md:15-20](../../docs/ARCHITECTURE.md#L15-L20)) |

Kesimpulan yang bisa dipertahankan: **keduanya komplementer, bukan pengganti.** `context-mode` tidak akan memberi briefing lintas agent atau handoff; `0x1-memory` tidak mencegah `cat` file 1 MB masuk context pada menit pertama. Yang benar-benar bertabrakan hanyalah *lapisan pencarian*: dua-duanya FTS5 + RRF, jadi jika `0x1-memory` ingin menyerap ide dari sini, yang bisa dipinjam adalah **tabel trigram terpisah untuk path/identifier** ([schema.ts:112-121](https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts#L112-L121)) — `0x1-memory` saat ini mengandalkan `unicode61` + exact quoting untuk token pendek ([docs/ARCHITECTURE.md:79](../../docs/ARCHITECTURE.md#L79)).

### 5.2 Overlap yang lebih mengejutkan: `band` vs `usage_ledger`

`0x1-memory` punya `usage_ledger` (`provider`, `model`, `operation`, `input_tokens`, `output_tokens`, `estimated_cost_usd`, dan `status` yang bisa bernilai `budget_blocked`) ([docs/ARCHITECTURE.md:80](../../docs/ARCHITECTURE.md#L80)). `ponytail` punya `band` dengan CSV per project berisi cost/token/turn/reuse/test-status. Persamaan: sama-sama per sesi, sama-sama memisahkan komponen biaya, dan sama-sama menolak mengarang angka saat data tidak tersedia. Bedanya, `band` memecah cache write 5 menit vs 1 jam dan cache read ([band-import.js:22-41](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-band-import.js#L22-L41)), sedangkan `usage_ledger` `0x1-memory` hanya menyimpan `input_tokens`/`output_tokens` ([docs/ARCHITECTURE.md:80](../../docs/ARCHITECTURE.md#L80)).

Perbedaan yang layak dicatat: `band` mengambil angka **dari transcript host** (Claude Code), sehingga akurat terhadap yang ditagih host tanpa memanggil API provider; `0x1-memory` menghitung dari respons LLM-nya sendiri. `band` juga menyimpan `reuse_pct` (persentase kode baru yang memanggil fungsi yang sudah ada) — metrik yang tidak dimiliki `0x1-memory` dan tidak ada padanannya di `context-mode`.

### 5.3 Yang (mungkin) layak ditiru — dengan hedge

1. **Konstanta sebagai kontrak dengan komentar keputusan.** `context-mode` menaruh setiap angka di satu file dengan alasan + nomor issue di komentarnya ([constants.ts:1-60](https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts#L1-L60)). Ini pola dokumentasi yang murah dan tahan lama. *Hedge:* belum tentu cocok dengan organisasi `src/` `0x1-memory`.
2. **Deny yang memberi jalan keluar, bukan hanya menolak.** Pesan deny `context-mode` menyebut ukuran asli + call pengganti. `0x1-memory` sudah memakai briefing + `memory_get`, tetapi tidak memblokir tool call; ide "blokir + tunjukkan alternatif" adalah perluasan yang mungkin, bukan keharusan.
3. **Tabel trigram untuk path/identifier.** Relevan jika recall `0x1-memory` sering meleset pada nama file atau simbol.
4. **Kebijakan "tidak ada estimasi biaya jika harga tidak diketahui"** dari `band` ([band-import.js:20-22](https://github.com/DietrichGebert/ponytail/blob/main/hooks/ponytail-band-import.js#L20-L22)) — sejalan dengan klaim "zero silent fallback" `0x1-memory`.

### 5.4 Yang **tidak** perlu diambil

- `ponytail` sebagai arsitektur: tidak ada yang bisa diintegrasikan; ia hanya teks. Satu-satunya bagian yang "berbentuk sistem" adalah `band`, dan itu terikat ke Claude Code.
- Model lisensi ELv2 `context-mode` bila `0x1-memory` (MIT) ingin tetap permisif.
- Pola "ganti output dengan 96 byte + pointer" untuk `0x1-memory`: itu strategi *context window*, sedangkan `0x1-memory` adalah *memory daemon*; menambahkan hook rewrite akan menduplikasi `context-mode` di dalam produk yang fokusnya berbeda.

### 5.5 Catatan kompetitif (hati-hati)

`context-mode` menyebut "memory" di dua tempat: (a) file memory host yang dibaca live, (b) **Gateway Memory** berbayar untuk berbagi lintas sesi/agent/mesin ([README.md:605-612](https://github.com/mksglu/context-mode/blob/main/README.md#L605-L612)). Secara positioning, (b) adalah kompetitor paling langsung `0x1-memory` — tetapi produknya hosted, berlangganan, dan bukan bagian dari repo yang saya baca. Saya **tidak** mengaudit Gateway (tidak ada source-nya di repo ini), jadi perbandingan fiturnya **tidak terverifikasi**.

---

## 6. Yang Tidak Terverifikasi

| Klaim | Status | Yang sudah dicek |
| :--- | :--- | :--- |
| Angka benchmark `ponytail` (−53% LOC, −26% cost, dst.) | Klaim first-party | Metodologi lengkap ada di `benchmarks/results/2026-10-07-agentic.md`; tidak direproduksi |
| "works with 20 agents" (`ponytail`) | Tidak terverifikasi | `INSTALL.md` punya 17 host eksplisit + 1 "other"; badge menulis 20 |
| API `modules`/`register.tsx` Claude Code | Tidak terverifikasi | Hanya dari manifest + README; tidak diuji pada Claude Code 2.1.290+ |
| Efektivitas nyata prompt `ponytail` di OpenCode `1.19.6` | Tidak terverifikasi | Plugin terdaftar (`opencode debug config`), mode `full` aktif; tidak ada pengukuran output |
| Angka "99,4% byte saved" `context-mode` | Klaim first-party | Bench 36 baris ≥10 KB, file hasil ada di repo; tidak direproduksi |
| `~$5.49 saved lifetime` dari `ctx_stats` | Tidak terverifikasi | Berasal dari tool v1; rumus tidak ada di kode v2 |
| Perilaku Gateway Memory/Recall `context-mode` | Tidak terverifikasi | Layanan hosted, tidak ada source di repo |
| Apakah skew versi di §3.7 menyebabkan kehilangan data | Tidak terverifikasi | Hanya terbukti error hook terjadi 6.594 kali; dampak fungsional tidak diukur |

---

## Sumber Primer

**Repo & metadata**
- `https://github.com/DietrichGebert/ponytail` — `git clone --depth 1`, commit `14f133a`, `package.json` v`5.3.3`
- `https://github.com/mksglu/context-mode` — `git clone --depth 1`, commit `46924fa`, `package.json` v`2.2.12`
- `gh api repos/DietrichGebert/ponytail` (stars 208.684, forks 12.120, open issues 335, MIT, default `main`)
- `gh api repos/mksglu/context-mode` (stars 36.011, forks 2.455, open issues 13, license `NOASSERTION`, default `main`)
- `npm view @dietrichgebert/ponytail` → `5.3.3` (MIT); `npm view context-mode` → `2.2.12` (Elastic-2.0)

**Ponytail — file yang dibaca**
- `README.md` (terutama L80-82, L94, L124-138, L140-154, L156-182, L184-197, L202)
- `INSTALL.md` (L72-98 OpenCode; 21 heading host), `AGENTS.md` (L1-32)
- `skills/ponytail/SKILL.md` (L15-52), `skills/ponytail-review/SKILL.md`, `commands/ponytail-review.toml`
- `hooks/ponytail-instructions.js` (L11-92), `hooks/ponytail-config.js` (L4-18, L63-76), `hooks/ponytail-map.js` (L9-42)
- `hooks/ponytail-activate.js` (L28-161), `hooks/ponytail-mode-tracker.js` (L47-80), `hooks/ponytail-runtime.js` (L105-128)
- `hooks/claude-codex-hooks.json` (L1-40), `hooks/claude-band.json` (L1-5)
- `hooks/band/metrics.ts` (L14-63, L125-131, L284, L306-317), `hooks/band/ledger.js`, `hooks/band/board.ts` (L588), `hooks/ponytail-band-import.js` (L18-41)
- `.opencode/plugins/ponytail.mjs` (L31-35, L144-155, L158-196)
- `.claude-plugin/plugin.json` (L9-39), `.claude-plugin/marketplace.json`
- `benchmarks/results/2026-10-07-agentic.md`, `tests/grok-plugin.test.js` (L16)

**context-mode — file yang dibaca**
- `README.md` (L3-29, L50-72, L390-458, L537-604, L605-612, L684-697)
- `docs/how-it-works.md` (L6-57, L59-68, L70-76, L109-135, L137-166), `docs/tools.md` (L3-16)
- `src/core/contracts/constants.ts` (L5, L15-46, L98, L100-104, L112-142, L183, L229, L490, L527)
- `src/core/store/schema.ts` (L9-21, L29-47, L66-80, L112-133)
- `src/core/store/fts.ts` (L36-60, L382-401)
- `src/core/policy/decide.ts` (L1-6, L68), `src/core/sandbox/cap.ts` (L5-13)
- `src/core/tools/stats.ts` (L91-120, L337-350)
- `src/core/index/auto-memory.ts` (L1-28)
- `src/adapters/table.ts` (L18-118), `src/core/contracts/agents.ts` (L1-3)
- `src/entries/opencode.ts` (L1-20), `src/entries/server.ts` (L1-30)
- `src/core/hooks/dispatch.ts` (L1-50), `build/build.mjs` (L313), `build/manifests.ts`
- `LICENSE` (L18-28), `package.json`

**Lokal (bukti runtime)**
- `~/.config/opencode/opencode.jsonc` — `plugin: ["context-mode", "@dietrichgebert/ponytail"]`, tanpa entry MCP `context-mode`
- `opencode debug config` (OpenCode `1.19.6`) — plugin resolve: `context-mode`, `@dietrichgebert/ponytail`, `orca-opencode-status.js`, `0x1-memory.js`
- `~/.cache/opencode/packages/context-mode@latest/node_modules/context-mode/package.json` → `2.2.12`
- `~/.cache/opencode/packages/@dietrichgebert/ponytail@latest/package.json` → dependency `@dietrichgebert/ponytail: 5.3.3`
- `npm ls -g` → `context-mode@1.0.169`; `$(npm root -g)/context-mode` (punya `configs/antigravity-cli`)
- `~/.context-mode/` — 43 `context.db` (113 MB), `hook-errors.log` (6.594 baris, 6,2 MB)
- `~/.config/ponytail/` — `config.json` (`{"defaultMode":"full"}`), `band/` (134 CSV), `~/.config/opencode/.ponytail-active` (`full`)
- MCP tools `ctx_doctor` dan `ctx_stats` (v1.0.169) — output dikutip apa adanya di §3.7

**0x1-ai-memory (untuk bagian relevansi)**
- [README.md](../../README.md) — positioning, Handoff, briefing
- [docs/ARCHITECTURE.md](../../docs/ARCHITECTURE.md) — L13-20 (arsitektur), L77-80 (FTS5/`sqlite-vec`/RRF `K=20`/`usage_ledger`), L89 (token budget), L119 (MCP tools)
- [src/mcp.rs](../../src/mcp.rs) — definisi `memory_search`, `memory_get`, `memory_timeline`, `memory_save`, `memory_update`
- [src/server.rs](../../src/server.rs) — `POST /v1/hooks/{client}`
- [docs/research/opencode-and-usage-billing.md](opencode-and-usage-billing.md) — konteks integrasi OpenCode & usage ledger

**URL utama**

- Repo ponytail: <https://github.com/DietrichGebert/ponytail> · README: <https://github.com/DietrichGebert/ponytail/blob/main/README.md> · INSTALL: <https://github.com/DietrichGebert/ponytail/blob/main/INSTALL.md> · prompt: <https://github.com/DietrichGebert/ponytail/blob/main/skills/ponytail/SKILL.md> · benchmark: <https://github.com/DietrichGebert/ponytail/blob/main/benchmarks/results/2026-10-07-agentic.md>
- Situs ponytail: <https://ponytail.dev> · npm: <https://www.npmjs.com/package/@dietrichgebert/ponytail>
- Repo context-mode: <https://github.com/mksglu/context-mode> · README: <https://github.com/mksglu/context-mode/blob/main/README.md> · how-it-works: <https://github.com/mksglu/context-mode/blob/main/docs/how-it-works.md> · tools: <https://github.com/mksglu/context-mode/blob/main/docs/tools.md> · arsitektur: <https://github.com/mksglu/context-mode/tree/main/docs/architecture> · kontrak konstanta: <https://github.com/mksglu/context-mode/blob/main/src/core/contracts/constants.ts> · skema DB: <https://github.com/mksglu/context-mode/blob/main/src/core/store/schema.ts> · lisensi: <https://github.com/mksglu/context-mode/blob/main/LICENSE>
- Situs context-mode: <https://contextmode.ai> · npm: <https://www.npmjs.com/package/context-mode>
- Metadata API: <https://api.github.com/repos/DietrichGebert/ponytail> · <https://api.github.com/repos/mksglu/context-mode>
