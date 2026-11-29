# Riset Sumber Primer: Backup Lokal, Format Export/Import Portabel, & Sinkronisasi Lintas Perangkat untuk `0x1-ai-memory`

> **Lingkup & Provenance:** Investigasi dilakukan 29 November 2026 terhadap source code `0x1-ai-memory` `v0.5.0` ([Cargo.toml](../../Cargo.toml), [docs/ARCHITECTURE.md](../ARCHITECTURE.md), [src/db.rs](../../src/db.rs), [src/project.rs](../../src/project.rs), [src/scrub.rs](../../src/scrub.rs), [src/distill.rs](../../src/distill.rs), [src/embed.rs](../../src/embed.rs), [src/config.rs](../../src/config.rs), [src/models.rs](../../src/models.rs), [src/hooks.rs](../../src/hooks.rs), [src/main.rs](../../src/main.rs), [src/server.rs](../../src/server.rs)) serta dokumentasi dan spesifikasi primer dari SQLite (`sqlite.org`), GitHub (`docs.github.com`), Atuin (`docs.atuin.sh`), Beads (`github.com/steveyegge/beads`), Litestream (`litestream.io`), Turso/libSQL (`docs.turso.tech`), spesifikasi enkripsi `age` (`c2sp.org/age` / crate Rust `docs.rs/age/`), dan JSON Lines (`jsonlines.org`). Tidak ada source code, skema, atau konfigurasi proyek yang diubah oleh dokumen riset ini.

---

## 1. Ringkasan Eksekutif & Rekomendasi Utama

`0x1-ai-memory` saat ini menyimpan seluruh state di satu file SQLite WAL (`~/.0x1-memory/memory.db`) tanpa perintah CLI maupun endpoint HTTP untuk backup, export/import, atau sinkronisasi antar mesin ([src/config.rs](../../src/config.rs#L32-L40), [src/main.rs](../../src/main.rs#L45-L134), [src/server.rs](../../src/server.rs#L87-L155)). Karena kebutuhan **pemulihan bencana lokal**, **migrasi antar laptop**, dan **sinkronisasi multi-device berkelanjutan** memiliki trade-off integritas dan konflik yang berbeda, ketiganya harus dipisahkan menjadi tiga mekanisme yang bersih:

1. **Local Disaster Backup (Backup Biner Atomik di Mesin yang Sama):**
   - **Rekomendasi:** Gunakan perintah SQLite **`VACUUM INTO`** (atau SQLite Online Backup API) ke `~/.0x1-memory/backups/` dengan izin `0o600` dan rotasi retensi — **bukan** `cp` / `std::fs::copy` pada `memory.db` yang sedang aktif WAL.
   - **Kesesuaian Codebase:** Pola ini sudah dipakai langsung di `MemoryDb::rescrub_once` ([src/db.rs](../../src/db.rs#L278-L287)) untuk membuat `{name}.pre-rescrub-{UTC}.backup`. `VACUUM INTO` menghasilkan satu file mandiri yang konsisten secara transaksional, terdefragmentasi, dan bebas residu halaman terhapus.

2. **Portable Export / Import (`schema_version: 1`) untuk Pindah Laptop & Arsip:**
   - **Rekomendasi:** Sediakan format JSON/JSONL portabel (`0x1-memory export` / `import`) yang **hanya** mengekspor `projects` (tanpa `root_paths_json`), `memories`, dan opsional `memory_recall_stats`. Kecualikan secara ketat `settings` (`api_key`), `raw_events`, `memories_vec`, dan `client_connections`, serta blokir proyek `local_only` / `paused` secara default.
   - **Pemulihan & Indeks:** Sebelum `import`, daemon wajib membuat safety snapshot via `VACUUM INTO`. Saat `import` selesai, trigger FTS5 (`memories_ai` / `memories_au`, [src/db.rs](../../src/db.rs#L149-L162)) langsung mengaktifkan pencarian kata kunci secara instan, sementara worker latar existing ([src/distill.rs](../../src/distill.rs#L390-L413)) otomatis membangun ulang vektor `float[384]` lewat `memories_missing_embeddings` ([src/db.rs](../../src/db.rs#L1611-L1636)) tanpa perlu menyimpan blob vektor di file export.

3. **Cross-Device Sync (Termasuk GitHub Private Repo):**
   - **Aturan Keras:** **Jangan pernah** menaruh `memory.db`, `-wal`, atau `-shm` mentah ke GitHub, iCloud Drive, Dropbox, Google Drive, atau OneDrive. SQLite secara resmi memperingatkan bahwa file-locking broken pada network filesystem/sync folder dan pemisahan 3 file WAL menyebabkan korupsi database, ditambah konflik biner di Git.
   - **Rekomendasi Arsitektur:** Gunakan pola **dual-layer** seperti Atuin Sync v2 (pisahkan *source-of-truth portabel* dari *derived local SQLite index*). Untuk sinkronisasi berbasis **Private GitHub Repo**, simpan **1 file JSON per memori** (`memories/<bucket>/<mem_id>.json`) + manifest proyek (`projects/<proj_id>.json`) agar ID `mem_<uuid_v7>` ([src/db.rs](../../src/db.rs#L951)) menghasilkan **0% konflik Git struktural** saat dua laptop membuat memori paralel.
   - **Prasyarat Wajib Sebelum Sync Aktif:**
     1. Tambahkan dukungan *tombstone / soft-delete* (saat ini `delete_memory` di [src/db.rs](../../src/db.rs#L1224-L1249) melakukan `DELETE` fisik, yang dapat membangkitkan kembali memori terhapus/"zombie" saat sync antar laptop).
     2. Terapkan **re-scrub gate** via `scrub::redact_secrets` ([src/scrub.rs](../../src/scrub.rs#L88-L104)) dan **hard gate `privacy_mode`** (`local_only` / `paused`) sebelum menulis ke vault.
     3. Sediakan enkripsi E2EE opsional berbasis spesifikasi `age` (`*.json.age`) di Fase 3 untuk zero-trust storage di GitHub.

---

## 2. Audit Skema `0x1-ai-memory` Saat Ini & Klasifikasi Data

Hasil pembacaan langsung `init_schema` ([src/db.rs](../../src/db.rs#L66-L236)) dan `Settings` ([src/config.rs](../../src/config.rs#L108-L246)) menemukan **8 tabel inti + 2 virtual table** dengan klasifikasi portabilitas sebagai berikut:

| Tabel / Objek (`src/db.rs`) | Kolom Kunci & Catatan Implementasi | Klasifikasi Export & Sync | Alasan Teknis & Penanganan Khusus |
| :--- | :--- | :--- | :--- |
| **`projects`** ([L75-L83](../../src/db.rs#L75-L83)) | `id`, `name`, `remote_url`, `root_paths_json`, `privacy_mode`, `created_at`, `updated_at` | **Portabel Sebagian** | Pertahankan `id`, `name`, `remote_url`, `privacy_mode`, `created_at`, `updated_at`. **Wajib buang/strip `root_paths_json`** karena berisi path lokal mesin (mis. `/Users/...`) yang tidak valid di mesin lain dan membocorkan struktur host/username OS. |
| **`memories`** ([L116-L132](../../src/db.rs#L116-L132)) | `id` (`mem_<uuid_v7>`), `scope`, `project_id`, `session_id`, `source_client`, `memory_type`, `title`, `summary`, `content`, `files_json`, `tags_json`, `status`, `superseded_by`, `created_at`, `updated_at` | **Wajib (Inti Portabel)** | Pengetahuan terdistilasi berdurasi panjang. Saat ini `status` hanya mengenal `active\|pinned\|superseded\|archived` ([src/models.rs](../../src/models.rs#L377-L384)); perlu status tombstone `deleted` untuk sync multi-device. |
| **`memory_recall_stats`** ([L204-L209](../../src/db.rs#L204-L209)) | `memory_id`, `recall_count`, `last_recalled_at`, `clients_json` | **Opsional** (Export: Ya; Sync: Opsional/Terpisah) | Berguna saat pindah laptop agar ranking/statistik recall terbawa. Namun di Git sync, `record_memory_recalls` ([src/db.rs](../../src/db.rs#L1099-L1148)) terpanggil setiap `SessionStart`/`memory_search` sehingga memicu commit churn jika disatukan dengan file memori. |
| **`memories_fts`** ([L138-L162](../../src/db.rs#L138-L162)) | Virtual table FTS5 (`unicode61`) + trigger `memories_ai`/`ad`/`au` | **Exclude (Derived Index)** | Terbangun otomatis oleh SQLite trigger setiap kali tabel `memories` di-insert/update saat import. |
| **`memories_vec`** ([L164-L167](../../src/db.rs#L164-L167)) | Virtual table `sqlite-vec` `vec0`, kolom `embedding float[384]` (`distance_metric=cosine`) | **Exclude (Derived Index)** | Menyimpan `384 * 4 = 1.536` byte float little-endian per memori ([src/config.rs](../../src/config.rs#L9), [src/db.rs](../../src/db.rs#L3224)) + shadow tables `vec0`. Biner non-diffable & bergantung model embedding aktif; dibangun ulang otomatis oleh `memories_missing_embeddings`. |
| **`settings`** ([L199-L202](../../src/db.rs#L199-L202)) | Key-value untuk 13 setting ([src/config.rs](../../src/config.rs#L108-L246)) + flag `_meta:*` ([src/db.rs](../../src/db.rs#L371-L390)) | **WAJIB EXCLUDE** | Menyimpan `api_key` plaintext (kecuali `env:VAR`), `base_url`, serta state mesin lokal (`onboarding_completed`, `_meta:rescrub_v1`). Membocorkan `api_key` ke export/Git adalah insiden keamanan kritis. |
| **`raw_events`** ([L100-L110](../../src/db.rs#L100-L110)) | `id`, `session_id`, `project_id`, `source_client`, `event_type`, `tool_name`, `payload_json`, `distilled`, `created_at` | **WAJIB EXCLUDE** | Buffer sementara hasil hook yang otomatis kedaluwarsa oleh `prune_old_raw_events` ([src/db.rs](../../src/db.rs#L926-L941), default 14 hari). Berukuran besar dan menyimpan potongan prompt/tool output mentah sebelum distilasi. |
| **`client_connections`** ([L184-L197](../../src/db.rs#L184-L197)) | `client_id`, `detected`, `connected`, `config_paths_json`, `config_backup_path`, `last_heartbeat_at`, dll. | **WAJIB EXCLUDE** | 100% spesifik instalasi CLI/path konfigurasi mesin lokal (`~/.claude.json`, `~/.codex/`, `~/.gemini/`). |
| **`sessions`** ([L85-L96](../../src/db.rs#L85-L96), [L227-L234](../../src/db.rs#L227-L234)) | `id`, `project_id`, `source_client`, `host`, `external_session_id`, `branch`, `started_at`, `ended_at`, `last_turn_at`, `status` | **Exclude Default (Opsional)** | `memories.session_id` bersifat nullable dan tidak ada `FOREIGN KEY` ketat di DDL `memories` yang menolak insert tanpa `sessions`. Menyimpan `external_session_id`, nama branch, host (`t3-code`/`orca`/`terminal`), dan pola waktu lokal. |
| **`usage_ledger`** ([L169-L181](../../src/db.rs#L169-L181)) | `id`, `provider`, `model`, `operation`, `input_tokens`, `output_tokens`, `estimated_cost_usd`, `status`, `error_message`, `created_at` | **Exclude Default (Opsional)** | Telemetri biaya lokal. Jika digabung antar laptop, perhitungan batas harian lokal (`daily_token_cap` / `daily_cost_cap_usd`) bisa tercampur jika tidak ditandai origin mesin. |

### Temuan Kritis Terkait Identitas Proyek & Privacy Gate
1. **Identitas Proyek Cross-Device (`src/project.rs`):**
   - `resolve_project` ([src/project.rs](../../src/project.rs#L15-L62)) menghitung `identity_key` = `remote:{normalized_remote_url}` bila ada git remote, atau `path:{root_path}` bila tidak ada ([L45-L48](../../src/project.rs#L45-L48)), lalu di-hash SHA-256 menjadi `proj_<16_hex>` ([L50-L53](../../src/project.rs#L50-L53)).
   - `normalize_remote_url` ([src/project.rs](../../src/project.rs#L147-L172)) menyamakan `git@github.com:User/Repo.git`, `https://github.com/user/Repo`, dan `ssh://git@github.com/User/Repo.git/` menjadi `github.com/user/repo`. Artinya, **untuk seluruh repo Git yang memiliki `origin` sama, `project_id` otomatis identik di macOS, Linux, dan Windows tanpa mapping manual.**
   - Sebaliknya, direktori tanpa git remote (`path:{root_path}`) menghasilkan `proj_<hash>` yang **terikat ke path lokal mesin asal**; importer perlu menandai proyek tanpa `remote_url` agar tidak tertukar dan mengizinkan remap manual saat pindah laptop.
2. **Privacy Mode Hard Gate:**
   - `projects.privacy_mode` bernilai `'full' | 'local_only' | 'paused'` ([src/models.rs](../../src/models.rs#L9,L386-L392)), dan beberapa query existing juga mewaspadai nilai historis `'private'` ([src/db.rs](../../src/db.rs#L2088), [src/hooks.rs](../../src/hooks.rs#L98)).
   - Proyek dengan `privacy_mode IN ('local_only', 'paused', 'private')` **harus dikecualikan secara keras** dari semua jalur cloud sync dan export standar.
3. **Hard Delete vs Sync Resurrection:**
   - Saat ini `MemoryDb::delete_memory` ([src/db.rs](../../src/db.rs#L1224-L1249)) menghapus baris secara permanen dari `memories`, `memories_vec`, dan `memory_recall_stats`. Tanpa tombstone, penghapusan di Laptop A tidak bisa disebar ke Laptop B dan justru berisiko ter-import kembali dari Laptop B saat sinkronisasi berikutnya.

---

## 3. Mengapa Tidak Menaruh `memory.db` Mentah di GitHub / iCloud / Dropbox

Dokumentasi resmi SQLite dan GitHub membuktikan secara teknis mengapa menyinkronkan file `memory.db` secara langsung bukan sekadar kurang rapi, melainkan **berisiko merusak data dan membocorkan kredensial**:

1. **Korupsi Database di Cloud Sync Folder (iCloud Drive, Dropbox, Google Drive, OneDrive) & Network Filesystem:**
   - `0x1-ai-memory` membuka SQLite dengan `PRAGMA journal_mode = WAL;` ([src/db.rs](../../src/db.rs#L70)). Pada mode WAL, satu database aktif terdiri atas **3 file yang terikat secara atomik**: `memory.db`, `memory.db-wal` (Write-Ahead Log), dan `memory.db-shm` (indeks WAL berbasis shared memory `mmap`).
   - Dokumentasi resmi SQLite **`https://www.sqlite.org/wal.html`** menegaskan secara eksplisit: *"WAL does not work over a network filesystem"* karena `mmap` shared memory (`-shm`) membutuhkan koherensi memori antar proses di host yang sama.
   - Dokumentasi **`https://www.sqlite.org/howtocorrupt.html`** (§2.1 *Filesystems with broken or missing lock implementations* dan §1.3 tentang *hot journals/WAL*) menjelaskan bahwa filesystem jaringan maupun mekanisme sinkronisasi file latar belakang tidak menjamin POSIX advisory lock dan sering menyalin/mengunggah `memory.db` tidak serentak dengan `-wal`/`-shm` (atau mengabaikan file jurnal aktif).
   - Pada cloud sync folder, jika daemon di Laptop A dan Laptop B sama-sama aktif, sinkronisasi asinkron menghasilkan *split-brain* / *conflicted copy* (`memory (conflicted copy).db`) dan mismatch halaman antara `memory.db` dan `-wal`, berujung error `database disk image is malformed`.
2. **Binary Merge Conflict & Pembengkakan Repo di Git / GitHub:**
   - File `.db` SQLite adalah format biner terindeks B-tree. Jika Laptop A menambah 1 memori dan Laptop B menambah 1 memori secara paralel, Git tidak dapat melakukan *3-way text merge* pada `memory.db` dan selalu gagal dengan binary merge conflict.
   - Setiap perubahan kecil pada B-tree/FTS5/vec0 menulis ulang banyak halaman 4 KB sehingga histori `.git/objects` membengkak cepat dari setiap sesi coding. Dokumentasi resmi GitHub (*About large files on GitHub*, `docs.github.com`) menetapkan **peringatan push pada file > 50 MiB**, **penolakan keras (hard block) pada file > 100 MiB**, batas unggah web 25 MiB, serta rekomendasi menjaga total ukuran repositori **< 1 GB** (dan sangat disarankan < 5 GB).
   - Selain itu, `memory.db` mentah juga ikut membawa `memories_vec` (`1.536` byte/vektor mentah + shadow tables), `raw_events`, serta tabel **`settings` berisi `api_key`** — yang melanggar prinsip privasi dan dapat memicu penolakan **GitHub Secret Scanning Push Protection**.
3. **Alternatif Aman untuk Backup File Biner Lokal:**
   - Dokumentasi SQLite **`https://www.sqlite.org/lang_vacuum.html`** dan **`https://www.sqlite.org/backup.html`** menegaskan bahwa penyalinan file database hidup dengan utilitas sistem file biasa (`cp`) rentan menghasilkan snapshot korup jika transaksi tulis sedang berjalan.
   - Solusi resmi SQLite yang aman untuk WAL aktif adalah **`VACUUM INTO <dest>`** (sudah dipakai di `src/db.rs:L282`) atau **SQLite Online Backup API** (`sqlite3_backup_init` / `step` / `finish`). Keduanya membaca snapshot konsisten lewat mesin transaksi SQLite sendiri; `VACUUM INTO` unggul untuk snapshot periodik/pre-import karena sekaligus membuang free-pages dan residu row terhapus, sedangkan Online Backup API unggul jika suatu saat dibutuhkan backup bertahap berbasis halaman tanpa lonjakan CPU rebuild penuh.

---

## 4. Evaluasi Opsi Sync & Storage (Perbandingan & Sumber Primer)

Berikut evaluasi 6 pendekatan backup/sync berdasarkan spesifikasi primer masing-masing teknologi dan kecocokannya dengan arsitektur single-binary Rust `0x1-ai-memory`:

| Opsi Storage / Sync | Mekanisme Kerja (Sumber Primer) | Dukungan Multi-Laptop Offline | Kompatibilitas `sqlite-vec` & Rust Stack | Keamanan & Privasi | Verdict untuk `0x1-ai-memory` |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **1. Private GitHub Repo (Git-backed Per-Memory Vault)** | Export/sync skema portabel (1 file JSON per memori + manifest proyek) ke repo Git privat; lokal SQLite tetap jadi cache/index pencari (pola dual-layer seperti Atuin/Beads). | **Sangat Baik** (offline-first, commit lokal, merge otomatis tanpa konflik untuk `mem_<uuid_v7>` baru). | **100% Kompatibel** (`sqlite-vec` tetap lokal; vektor dibangun ulang lokal via `memories_missing_embeddings`). | Butuh enforcement `private == true`, re-scrub gate, exclusion `local_only`, dan opsional `age` E2EE untuk zero-trust. | **Rekomendasi Utama (Cross-Device Sync)** |
| **2. GitHub Gist ("Secret" Gist)** | Repositori Git ringan berbasis snippet/file melalui web/API (`docs.github.com` *Creating gists* & REST API). | Buruk (tidak cocok untuk ratusan/ribuan file terstruktur per proyek). | Terpisah dari SQLite lokal, tetapi REST API Gist **memotong konten > 1 MB** (`truncated: true`), batas web 25 MB, limit rate API 5.000 req/jam (secondary limit ~100 concurrent / pacing mutasi). | **TIDAK AMAN:** Dokumen resmi GitHub menyatakan *"Secret gists are not private or encrypted"* — siapa saja yang punya URL dapat membacanya. | **Ditolak** |
| **3. Cloud Drive Folder (iCloud / Dropbox / Google Drive / Syncthing) + Vault/Export** | Folder cloud hanya menyinkronkan **file export / vault per-memori JSON** (bukan `memory.db` mentah!), lalu daemon mengimpor secara atomik ke `memory.db` lokal di luar folder cloud. | Baik, asal memakai file-per-memori yang di-write secara atomik (seperti `write_atomic_file` di [src/config.rs](../../src/config.rs#L66-L99)). | **100% Kompatibel** (DB WAL tetap di `~/.0x1-memory/memory.db`). | Tanpa riwayat commit Git; jika 2 laptop mengubah ID memori yang sama, Syncthing/iCloud menghasilkan file *sync-conflict* yang perlu dirapikan importer. | **Viable (Alternatif Tanpa Akun GitHub)** |
| **4. Litestream + S3 / Cloudflare R2** | Background process membaca frame WAL / file LTX secara kontinu dan mengirimkannya ke object storage S3/R2 (`litestream.io`). | **TIDAK COCOK** — Dokumentasi resmi Litestream menegaskan arsitektur **single-writer**; dua laptop menulis bersamaan ke tujuan replika yang sama memicu konflik frame WAL & desinkronisasi. | Terpisah (harus jalankan sidecar/Go atau port LTX, plus menyinkronkan biner DB termasuk `settings` & `raw_events` kecuali dipecah ke DB terpisah). | Tergantung enkripsi bucket / client-side. | **Hanya untuk Disaster Recovery Single-Host, Bukan Multi-Laptop Sync** |
| **5. Turso / libSQL (Embedded Replicas / Turso Sync)** | Embedded Replicas memakai *write forwarding* ke primary cloud (online) + page sync; Turso Sync memakai CDC logis (`push()`/`pull()`). | Embedded Replicas butuh koneksi saat write; Turso Sync mendukung write offline. | **Konflik Stack:** Dokumentasi resmi Turso (`docs.turso.tech`) menyebut peralihan dari ekstensi eksternal ke tipe vector native libSQL (`vector32`, `vector_top_k`) alih-alih ekstensi `sqlite-vec` (`vec0` di [Cargo.toml](../../Cargo.toml#L28) & [src/db.rs](../../src/db.rs#L164)). | Bergantung pada akun/server Turso Cloud atau self-hosted `sqld`; menyinkronkan seluruh skema DB. | **Ditolak** (terlalu invasif, mengganti `rusqlite` + `sqlite-vec`) |
| **6. Self-Hosted E2EE Sync Server (ala Atuin Sync v2)** | Record store append-only terenkripsi E2EE di server (SQLite/Postgres) terpisah dari DB indeks pencarian lokal yang dapat di-`rebuild` (`docs.atuin.sh`). | **Sangat Baik** (local-first, offline queue, verifikasi kriptografis penuh). | Sangat cocok secara konsep (memisahkan record sinkronisasi dari indeks pencarian/vektor lokal). | **Terbaik (Zero-Knowledge E2EE)**, tetapi mewajibkan pengguna atau pengembang mengoperasikan server relay + database backend. | **Target Jangka Panjang / Opsional Lanjutan** |

### Pelajaran Arsitektur Langsung dari Atuin & Beads
- **Dari Atuin Sync v2 (`docs.atuin.sh`):** Pisahkan *record store* yang disinkronkan dari *derived local database* (seperti `history.db` di Atuin; di `0x1-ai-memory` padanannya adalah `memory.db` dengan `memories_fts` + `memories_vec`). Dengan begitu, mesin baru cukup menarik record dan menjalankan rebuild lokal (`memories_missing_embeddings`), tanpa pernah menyinkronkan file indeks SQLite atau vektor mentah.
- **Dari Beads (`github.com/steveyegge/beads`):** Beads awalnya memakai SQLite lokal + satu file `.beads/issues.jsonl` di Git. Pada penggunaan paralel oleh banyak agent/perangkat, satu file `.jsonl` tunggal tetap sering memicu **merge conflict tekstual di Git** (terutama penambahan di akhir file dan suntingan berdekatan), memerlukan base file `.beads/beads.base.jsonl` untuk 3-way merge serta mekanisme flush daemon, hingga akhirnya versi modern Beads beralih ke Dolt (`refs/dolt/data`). Selain itu, Beads membuktikan pentingnya **tombstone** agar entitas yang sudah dihapus tidak bangkit lagi (*resurrection*) saat branch/mesin lama disinkronkan. **Implikasi langsung bagi `0x1-ai-memory`:** hindari satu file JSONL monolitik untuk Git sync; gunakan **1 file JSON per ID memori**!

---

## 5. Desain Format Portable Export/Import (`schema_version: 1`) & Strategi Git Merge Tanpa Konflik

### 5.1 Perbandingan Tata Letak File (Export Tunggal vs Sync Vault)

| Format | Cocok untuk Portable Export (Pindah Laptop)? | Cocok untuk Git Sync Multi-Laptop? | Perilaku Git Diff & Merge Conflict |
| :--- | :--- | :--- | :--- |
| **Single JSON Bundle** (`0x1-memory-export.json`) | **Ya (Terbaik untuk sekali pindah)** — 1 file mudah diunduh dari Web UI / dikirim via AirDrop/USB. | **Buruk** — Mengedit 1 memori menulis ulang seluruh bundel. Dua laptop yang sama-sama menulis pasti bentrok. | Diff besar dan hampir selalu *merge conflict*. |
| **Sorted Monolithic JSONL** (`memories.jsonl`, `jsonlines.org`) | **Ya (Streaming-friendly)** — Bagus untuk dataset besar karena dapat dibaca baris demi baris (`\n`-delimited UTF-8). | **Sedang / Rawan Konflik** — Seperti pengalaman Beads, penambahan baris bersamaan di EOF oleh 2 laptop sering memicu konflik Git pada baris terakhir. | Diff bersih per baris, tetapi konflik append di EOF tetap butuh custom merge driver. |
| **Per-Memory File + Project Manifest (Vault Direktori)** | Bisa di-tar/zip, meski kurang ringkas dibanding 1 file bundle. | **Ya (Optimal untuk Git Sync)** — 1 file = 1 memori (`<mem_id>.json`). | Penambahan memori di 2 laptop menyentuh nama file berbeda (`mem_0193a...` vs `mem_0193b...`) → **0% konflik Git**. |

**Keputusan Desain:**
- **Portable Export/Import (Fase 1):** Gunakan **Single JSON Bundle** (`.json`) untuk ukuran tipikal (<10.000 memori) atau **JSONL** (`.jsonl`, format `jsonlines.org`) untuk streaming/arsip besar.
- **Git Vault Sync (Fase 2+):** Gunakan **Per-Memory JSON Vault** berbasis direktori.

### 5.2 Struktur Direktori Vault & Skema Portabel (`schema_version: 1`)

#### Tata Letak Vault Direktori (Git-Friendly)
```text
ox1-memory-vault/
├── manifest.json                         # schema_version, exporter_version, generated_at
├── projects/
│   └── proj_a1b2c3d4e5f67890.json        # metadata proyek TANPA root_paths_json
└── memories/
    ├── global/
    │   └── mem_0193a8f1....json          # 1 file per global preference/memory
    └── proj_a1b2c3d4e5f67890/
        ├── mem_0193a902....json          # 1 file per project memory (<20 KB)
        └── mem_0193b114....json
```
*(Catatan skala: jika satu proyek tumbuh di atas ~5.000–10.000 file memori, direktori dapat di-shard per prefiks bulan/UUID `YYYY-MM/<mem_id>.json` atau `memories/<project_id>/<2-char-prefix>/<mem_id>.json` agar kinerja filesystem dan tree Git tetap cepat.)*

#### Skema JSON Portabel (`schema_version: 1`)
Untuk **Single JSON Bundle** (`0x1-memory-export.json`), seluruh bagian digabung dalam satu objek deterministik (key diurutkan / array diurutkan berdasarkan `id`); untuk **Per-Memory Vault**, struktur yang sama dipecah menjadi `manifest.json`, `projects/<id>.json`, dan `memories/<bucket>/<id>.json`.

```json
{
  "schema_version": 1,
  "exporter": "0x1-memory",
  "exporter_version": "0.5.0",
  "exported_at": "2026-11-29T13:00:00Z",
  "projects": [
    {
      "id": "proj_a1b2c3d4e5f67890",
      "name": "0x1-ai-memory",
      "remote_url": "github.com/raihan0x1/0x1-ai-memory",
      "privacy_mode": "full",
      "created_at": "2026-11-25T09:57:00Z",
      "updated_at": "2026-11-29T12:00:00Z"
    }
  ],
  "memories": [
    {
      "id": "mem_0193a8f12c4070008000123456789abc",
      "scope": "project",
      "project_id": "proj_a1b2c3d4e5f67890",
      "project_remote_url": "github.com/raihan0x1/0x1-ai-memory",
      "session_id": null,
      "source_client": "claude-code",
      "memory_type": "architecture",
      "title": "Gunakan VACUUM INTO sebelum rescrub",
      "summary": "Backup database hidup dengan VACUUM INTO mode 0600 sebelum mutasi massal.",
      "content": "MemoryDb::rescrub_once menjalankan VACUUM INTO ...",
      "files": ["src/db.rs"],
      "tags": ["sqlite", "backup"],
      "status": "active",
      "superseded_by": null,
      "created_at": "2026-11-28T10:15:00Z",
      "updated_at": "2026-11-28T10:15:00Z",
      "deleted_at": null
    }
  ],
  "recall_stats": [
    {
      "memory_id": "mem_0193a8f12c4070008000123456789abc",
      "recall_count": 4,
      "last_recalled_at": "2026-11-29T04:10:00Z",
      "clients": ["claude-code", "codex"]
    }
  ]
}
```

> **Catatan kesesuaian kolom dengan skema existing (`src/db.rs` & `src/models.rs`):**
> - Seluruh field `projects` (`id`, `name`, `remote_url`, `privacy_mode`, `created_at`, `updated_at`) dan `memories` (`id`, `scope`, `project_id`, `session_id`, `source_client`, `memory_type`, `title`, `summary`, `content`, `files`, `tags`, `status`, `superseded_by`, `created_at`, `updated_at`) sudah ada 1:1 di [src/db.rs](../../src/db.rs#L75-L132) dan [src/models.rs](../../src/models.rs#L4-L64).
> - Field `project_remote_url` bersifat denormalisasi ringan pada record memori agar remapping tetap bisa bekerja meski file proyek terpisah belum dibaca, dan `deleted_at` (plus status `"deleted"`) adalah tambahan Fase 2 untuk mekanisme tombstone.
> - `recall_stats` bersifat opsional (disertakan pada export migrasi laptop, dinonaktifkan default pada Git sync guna mencegah commit churn).

### 5.3 Aturan Soft-Delete / Tombstone, Konflik LWW, Remapping, & Rebuild Vektor

1. **Soft-Delete / Tombstone (Mencegah Zombie Memory):**
   - **Gap saat ini:** `MemoryDb::delete_memory` ([src/db.rs](../../src/db.rs#L1224-L1249)) menghapus baris dari `memories` secara permanen, sementara `normalize_status` ([src/models.rs](../../src/models.rs#L377-L384)) baru menerima `active`, `pinned`, `superseded`, `archived`.
   - **Solusi minimal:** Tambah status `"deleted"` (dan opsional kolom `deleted_at` atau memakai `updated_at` saat `status = 'deleted'`). Semua query recall/search existing sudah memfilter `status IN ('active', 'pinned')` (atau `!include_inactive`), sehingga memori berstatus `"deleted"` otomatis tidak tampil di briefing, pencarian, maupun graf kecuali diminta eksplisit.
   - Ketika user menghapus memori di mode sync aktif, daemon menandai `status = "deleted"`, menghapus vektornya dari `memories_vec`, memperbarui `updated_at`, dan mengosongkan `title`/`summary`/`content`/`files`/`tags` menjadi tombstone ringkas (`""`/`[]`) di file `<mem_id>.json` agar konten yang ingin dihapus tidak lagi aktif di state terbaru (catatan: histori Git plaintext sebelumnya tetap menyimpan blob lama kecuali repository di-squash/re-init atau dienkripsi dengan `age`).

2. **Resolusi Konflik LWW (*Last-Write-Wins*) Deterministik:**
   - Identitas unik memori adalah `id` (`mem_<uuid_v7>`, berbasis UUIDv7 berurutan waktu di [src/db.rs](../../src/db.rs#L951)).
   - Saat proses `import` atau `sync pull` memproses sebuah objek memori `M_in`:
     - **Belum ada di DB lokal:** `INSERT` baris ke `memories` dengan mempertahankan `id`, `created_at`, dan `updated_at` asli (jangan menimpa `id` dengan UUID baru seperti `create_memory`, karena akan memecah idempotensi dan link `superseded_by`). Trigger `memories_ai` langsung mengisi `memories_fts`.
     - **Sudah ada `M_loc` di DB lokal:** Parse `M_in.updated_at` dan `M_loc.updated_at` sebagai timestamp UTC (`chrono::DateTime::parse_from_rfc3339`):
       - Jika `M_in.updated_at > M_loc.updated_at`: lakukan `UPDATE memories` mengikuti field `M_in` (mengaktifkan trigger `memories_au`). **Jika `title`, `summary`, atau `content` berubah** (atau status berubah menjadi `deleted`/`archived`/`superseded`), jalankan `DELETE FROM memories_vec WHERE memory_rowid = (SELECT rowid FROM memories WHERE id = ?1)` (pola yang sama dengan `update_memory` di [src/db.rs](../../src/db.rs#L1213-L1219)).
       - Jika `M_in.updated_at < M_loc.updated_at`: abaikan `M_in` (state lokal lebih baru).
       - Jika `M_in.updated_at == M_loc.updated_at` dan isi berbeda (kasus langka jam identik): gunakan tie-breaker deterministik berbasis urutan prioritas status (`deleted > superseded > archived > pinned > active`), lalu perbandingan leksikografis hash konten agar kedua laptop konvergen ke state yang sama.
     - **Merge `memory_recall_stats` (jika diimpor):** Gunakan *monotonic merge*: `recall_count = MAX(local, incoming)`, `last_recalled_at = MAX(local, incoming)`, dan union `clients_json` (terbatas 8 entri terbaru sesuai [src/db.rs](../../src/db.rs#L1129)).

3. **Project Remapping via `remote_url`:**
   - Saat impor/sync menemukan entri proyek `P_in`:
     1. Jika `P_in.remote_url` ada (`Some(u)`), normalisasi ulang dengan `normalize_remote_url` ([src/project.rs](../../src/project.rs#L147-L172)), lalu cari proyek lokal yang memiliki `remote_url` ternormalisasi sama **atau** `id == P_in.id`.
     2. Jika cocok dengan proyek lokal yang sudah ada (mis. user meng-clone repo dari SSH ke HTTPS atau ke direktori berbeda di laptop baru), **petakan `memory.project_id` ke `id` proyek lokal tersebut** tanpa menimpa `root_paths_json` lokal.
     3. Jika belum ada di DB lokal, `INSERT` baris baru ke `projects` dengan `root_paths_json = '[]'` dan `privacy_mode = P_in.privacy_mode`. Ketika user nanti menjalankan hook/MCP di repo pada laptop baru, `MemoryDb::upsert_project` ([src/db.rs](../../src/db.rs#L415-L457)) otomatis mencocokkan `ident.id` dan menambahkan path lokal laptop baru ke `root_paths_json`.
     4. Jika `P_in.remote_url` bernilai `None` (proyek lokal non-Git), impor tetap menyimpan proyek dengan `root_paths_json = '[]'` dan menyarankan remap manual lewat flag CLI (mis. `--remap-project <old_id>=<new_id>`) bila path di laptop baru berbeda.

4. **Pre-Import Safety Snapshot (`VACUUM INTO`) & Re-Scrub Gate:**
   - **Pre-import snapshot:** Sebelum transaksi impor/merge menulis 1 baris pun ke `memory.db`, wajib jalankan `VACUUM INTO` ke `~/.0x1-memory/backups/memory.db.pre-import-<UTC>.backup` dengan mode `0o600` (identik dengan guard `rescrub_once` di [src/db.rs](../../src/db.rs#L278-L287)). Jika terjadi error di tengah impor, transaksi SQLite di-rollback dan user tetap memiliki snapshot pre-import bersih.
   - **Re-scrub gate pada export & sync push:** Aturan redaksi di `src/scrub.rs` dapat bertambah antar versi (alasan adanya migrasi `rescrub_v1`). Sebelum menulis objek memori ke JSON export atau file vault Git, wajib jalankan `scrub::redact_secrets` ([src/scrub.rs](../../src/scrub.rs#L88-L104)) pada `title`, `summary`, `content`, setiap elemen `files`, dan `tags`, serta strip `<private>...</private>` jika masih tersisa.

5. **Rebuild Vektor Otomatis di Latar Belakang (`memories_missing_embeddings`):**
   - Setelah import memasukkan ratusan/ribuan memori tanpa embedding, tabel virtual `memories_fts` langsung terisi oleh SQLite trigger sehingga pencarian BM25 aktif **seketika**.
   - Untuk komponen vektor (`memories_vec`), worker latar `spawn_distill_worker_with_shutdown` ([src/distill.rs](../../src/distill.rs#L46,L390-L413)) yang berjalan setiap **30 detik** sudah memanggil `db.memories_missing_embeddings(10, exclude_local_only)` ([src/db.rs](../../src/db.rs#L1611-L1636)) dan menghitung embedding 384-dimensi memakai `AllMiniLML6V2Q` ([src/embed.rs](../../src/embed.rs#L65)) atau API embedding yang dikonfigurasi.
   - **Keuntungan desain ini:** Tidak perlu kode rebuild terpisah yang rawan memicu rate-limit atau quota drain; impor 1.000 memori akan terindeks bertahap (10 memori per siklus 30 detik, atau dapat dipercepat oleh CLI/daemon ketika `embedding_mode == "local_onnx"` karena inferensi berlangsung 100% lokal tanpa biaya API).

---

## 6. Guardrail Keamanan & Privasi (GitHub & Cross-Device)

Menghubungkan memori developer ke layanan eksternal seperti GitHub membuka permukaan risiko baru yang harus dikunci secara arsitektural:

1. **Private Repo Enforcement (Wajib Privat, Tolak Public & Gist):**
   - Sebelum `sync push` pertama kali (atau ketika remote baru dikonfigurasi), jika remote berada di GitHub dan integrasi API/CLI digunakan, periksa visibilitas repo (`private == true` lewat `GET /repos/{owner}/{repo}`) dan **tolak keras** target repository `public` maupun GitHub Gist ("Secret" gist secara eksplisit dapat diakses publik lewat URL menurut dokumentasi GitHub).
   - Untuk remote Git generik (SSH/HTTPS di luar REST API), tampilkan peringatan eksplisit agar user memastikan repository remote berstatus privat atau menggunakan enkripsi `age`.

2. **Interaksi dengan GitHub Secret Scanning & Push Protection:**
   - Dokumentasi resmi GitHub (*Working with secret scanning and push protection*) menjelaskan bahwa Push Protection memblokir push yang mengandung pola token/kredensial (di CLI, web UI, maupun REST API yang mengembalikan status `409`). Di repository privat, Push Protection tersedia jika GitHub Advanced Security (GHAS) aktif atau melalui perlindungan pengguna.
   - **Implikasi bagi `0x1-ai-memory`:**
     - Lapis pertama: `scrub::redact_secrets` ([src/scrub.rs](../../src/scrub.rs#L12-L104)) sudah mendeteksi kunci Anthropic, OpenRouter, OpenAI, Google, GitHub (`ghp_`, `gho_`, `github_pat_`), GitLab, Slack, AWS `AKIA`, JWT, Bearer, header auth, URL password, PEM private key, dan assignment `*_TOKEN=`. Menjalankan ulang `redact_secrets` saat export/push meminimalkan risiko push ditolak Push Protection.
     - Lapis kedua (peringatan residu Git): jika sebuah token baru yang belum tercakup regex lolos ke commit Git plaintext, commit perbaikan berikutnya **tidak** menghapus token itu dari riwayat `.git/objects`. Oleh karena itu, **Fase 3 (`age` E2EE)** sangat krusial bagi pengguna yang menginginkan jaminan penuh terhadap histori Git.

3. **Hard Gate `local_only`, `paused`, dan `'private'`:**
   - Query pembacaan untuk export & vault sync wajib menerapkan predikat:
     ```sql
     WHERE (m.scope = 'global'
            OR COALESCE(p.privacy_mode, 'full') = 'full')
     ```
     (atau mengecualikan eksplisit `local_only`, `paused`, dan `'private'`, konsisten dengan [src/db.rs](../../src/db.rs#L1624,L2088) dan [src/distill.rs](../../src/distill.rs#L118-L137)).
   - Proyek berlabel `local_only` boleh ikut dalam **Local Disaster Backup** (`VACUUM INTO` di disk mesin lokal), tetapi **diblokir keras** dari Git/cloud vault sync. Untuk export CLI portabel manual ke file lokal, ekspor `local_only` harus **off secara default** dan hanya diizinkan lewat flag eksplisit (mis. `--include-local-only`) dengan peringatan jelas.

4. **Opsional `age` End-to-End Encryption (`*.json.age`) untuk Zero-Trust GitHub Storage:**
   - Meskipun repo GitHub berstatus *private*, server GitHub, Personal Access Token yang bocor, atau admin organisasi tetap dapat membaca file JSON plaintext.
   - **Solusi standar industri di ekosistem Rust:** crate **`age`** (`docs.rs/age/`, mengimplementasikan spesifikasi `c2sp.org/age` / `age-encryption.org/v1`) dengan enkripsi STREAM ChaCha20-Poly1305 dan penerima X25519 (`age::x25519::Identity`) atau passphrase scrypt (`age::scrypt::Recipient`).
   - **Strategi menjaga Git diff/ukuran tetap hemat saat memakai `age`:**
     - Enkripsi file per-memori menjadi `<mem_id>.json.age` (bukan satu tarball `.tar.age` raksasa yang selalu menghasilkan delta penuh tiap commit).
     - Karena setiap panggilan `age::Encryptor` menghasilkan ciphertext berbeda akibat file key acak per enkripsi, **jangan mengenkripsi ulang file yang kontennya tidak berubah**. Simpan indeks hash SHA-256 lokal (mis. di tabel `_meta` atau state cache sync lokal) sehingga hanya memori baru atau memori dengan `updated_at` / hash konten berubah yang ditulis ulang ke `<mem_id>.json.age`.
     - Simpan kunci privat `age` (`AGE-SECRET-KEY-1...`) di file terpisah berizin `0o600` di luar folder Git vault (atau OS Keychain), tidak pernah di dalam repository vault.

---

## 7. Roadmap Implementasi Bertahap

Untuk menjaga prinsip kode minimal dan menghindari kompleksitas prematur (*ponytail-friendly*), implementasi dipecah menjadi tiga fase independen:

### Fase 1: Local Disaster Backup + Portable Export / Import (`schema_version: 1`)
- **CLI & API:**
  - `0x1-memory backup [--output <path>]`: menjalankan `VACUUM INTO` ke `~/.0x1-memory/backups/memory.db.manual-<UTC>.backup` (mode `0o600`), plus rotasi backup lama.
  - `0x1-memory export --output <path.json|path.jsonl> [--project <id>] [--include-recall-stats]`: mengekspor `projects` (tanpa `root_paths_json`), `memories` (lewat `redact_secrets` gate), dan opsional `memory_recall_stats`; memblokir `local_only`/`paused` secara default.
  - `0x1-memory import <path> [--dry-run] [--remap-project <old=new>]`: membuat pre-import snapshot via `VACUUM INTO`, memvalidasi `schema_version == 1`, melakukan remapping `remote_url`, LWW upsert pada `memories`, dan membiarkan worker latar mengisi `memories_vec`.
- **UI Minimal:** Tombol Backup/Export/Import pada tab Engine atau Memories.

### Fase 2: Opt-in GitHub / Git Vault Sync (Per-Memory JSON + Tombstones)
- **Perubahan Skema Minimal:** Tambah status `"deleted"` di `normalize_status` ([src/models.rs](../../src/models.rs#L377-L384)) serta soft-delete tombstone pada `delete_memory` ([src/db.rs](../../src/db.rs#L1224-L1249)) bila sinkronisasi diaktifkan (atau konsisten sebagai soft-delete dengan retensi tombstone).
- **Perintah Sync:** `0x1-memory sync init <vault-dir-or-remote>`, `0x1-memory sync [--pull] [--push] [--dry-run]`:
  - Mematerialisasi vault direktori (`manifest.json`, `projects/<id>.json`, `memories/<bucket>/<id>.json`).
  - Mematuhi hard gate `privacy_mode == 'full'`, menjalankan `redact_secrets`, mengecek visibilitas repo GitHub `private == true` (jika terkonfigurasi dengan token), dan menjalankan `git pull --rebase` + import LWW + export delta + `git push`.

### Fase 3: Optional `age` End-to-End Encryption (`*.json.age`)
- Tambah dependensi crate `age` di `Cargo.toml` setelah Fase 2 stabil.
- Tambah opsi inisialisasi identitas X25519 / passphrase `age` di luar repo vault, enkripsi per-file berbasis content-hash dirty-tracking agar file tak berubah tidak di-re-encrypt, serta subcommand verifikasi integritas dekripsi lokal (terinspirasi `atuin store verify`).

---

## 8. Daftar Sumber Primer

### Source Code & Dokumentasi Internal `0x1-ai-memory` (`v0.5.0`)
- [Cargo.toml](../../Cargo.toml) (`L1-L39`: versi `0.5.0`, `rusqlite 0.38`, `sqlite-vec 0.1.6`, `fastembed 7.8`, `uuid` fitur `v7`)
- [docs/ARCHITECTURE.md](../ARCHITECTURE.md) (`L1-L147`: prinsip desain, 8 tabel inti + 2 virtual table, privacy mode, CLI)
- [src/config.rs](../../src/config.rs) (`L9`, `L12-L57`, `L66-L99`, `L108-L246`: `EMBEDDING_DIM = 384`, `AppPaths`, `write_atomic_file`, 13 keys `Settings` termasuk `api_key`)
- [src/db.rs](../../src/db.rs) (`L33-L236` DDL & PRAGMA WAL; `L240-L310` `rescrub_once` + `VACUUM INTO`; `L371-L390` `_meta:*`; `L394-L476` `upsert_project`; `L533-L540` `is_project_local_only`; `L926-L1081` `prune_old_raw_events`, `create_memory`, `set_memory_embedding`; `L1099-L1249` `record_memory_recalls`, `update_memory`, `delete_memory`; `L1611-L1636` `memories_missing_embeddings`; `L2088` guard `paused`/`private`; `L3224` ukuran byte `EMBEDDING_DIM * 4`)
- [src/project.rs](../../src/project.rs) (`L15-L62`, `L147-L172`: `resolve_project`, `proj_<sha256>`, `normalize_remote_url`)
- [src/scrub.rs](../../src/scrub.rs) (`L12-L180`: `redact_secrets`, aturan regex token/secret/PEM/JWT/URL/env, `scrub_and_truncate`, `scrub_json_value`)
- [src/distill.rs](../../src/distill.rs) (`L36-L69`, `L118-L137`, `L373-L417`: loop maintenance 30 detik, backfill 10 vektor per siklus, privacy gate `paused` & `local_only`)
- [src/embed.rs](../../src/embed.rs) (`L38-L95`: `AllMiniLML6V2Q` 384-dim ONNX lokal)
- [src/models.rs](../../src/models.rs) (`L4-L64`, `L377-L424`: struct `Project`/`Session`/`RawEvent`/`Memory`, `normalize_status`, `normalize_privacy_mode`, `normalize_client_id`)
- [src/hooks.rs](../../src/hooks.rs) (`L89-L98`: `paused`/`private` guard)
- [src/main.rs](../../src/main.rs) (`L45-L134`) & [src/server.rs](../../src/server.rs) (`L87-L155`, `L435-L448`)

### Spesifikasi & Dokumentasi Eksternal Primer
- **SQLite Official Documentation:**
  - *How To Corrupt An SQLite Database File* (§1.3 hot journals/WAL, §2.1–2.2 broken filesystem locks): https://www.sqlite.org/howtocorrupt.html
  - *Write-Ahead Logging (WAL)* ("WAL does not work over a network filesystem", 3-file atomicity): https://www.sqlite.org/wal.html
  - *VACUUM* (`VACUUM INTO` live consistent compacted snapshot): https://www.sqlite.org/lang_vacuum.html
  - *Using the SQLite Online Backup API*: https://www.sqlite.org/backup.html
- **GitHub Official Documentation (`docs.github.com`):**
  - *About large files on GitHub* (peringatan 50 MiB, blokir keras 100 MiB, web 25 MiB, rekomendasi repo < 1 GB / < 5 GB): https://docs.github.com/en/repositories/working-with-files/managing-large-files/about-large-files-on-github
  - *Creating gists* (Secret Gist tetap dapat diakses publik lewat URL, bukan privat/terenkripsi; batas ukuran file & truncasi API 1 MB): https://docs.github.com/en/get-started/writing-on-github/editing-and-sharing-content-with-gists/creating-gists
  - *Working with secret scanning and push protection* (blokir CLI/UI/REST API `409`, aktivasi di private repo dengan GHAS): https://docs.github.com/en/code-security/secret-scanning/working-with-secret-scanning-and-push-protection
  - *Rate limits for the REST API* (5.000 req/jam autentikasi standar, batas konkurensi & mutasi sekunder, respons `403`/`429`): https://docs.github.com/en/rest/using-the-rest-api/rate-limits-for-the-rest-api
- **Prior Art & Standar Terkait:**
  - **Atuin Sync v2** (arsitektur record store terenkripsi E2EE terpisah dari search DB lokal & `store rebuild`): https://docs.atuin.sh/
  - **Beads (`steveyegge/beads`)** (pengalaman SQLite + JSONL di Git, masalah merge conflict file JSONL tunggal, kebutuhan tombstones untuk mencegah resurrection, serta migrasi ke Dolt): https://github.com/steveyegge/beads
  - **Litestream** (arsitektur streaming WAL/LTX *single-writer* ke S3/R2): https://litestream.io/how-it-works/
  - **Turso / libSQL** (Embedded Replicas *write forwarding*, Turso Sync CDC, serta native vector types vs `sqlite-vec`): https://docs.turso.tech/features/embedded-replicas dan https://docs.turso.tech/sync
  - **`age` Encryption Specification & Rust Crate** (C2SP `age-encryption.org/v1`, ChaCha20-Poly1305 STREAM, X25519 & scrypt): https://c2sp.org/age dan https://docs.rs/age/
  - **JSON Lines Specification**: https://jsonlines.org/
