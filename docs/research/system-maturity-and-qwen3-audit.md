# Audit Kematangan Sistem & Kualitas Retrieval `0x1-ai-memory` `v0.6.5` (`Qwen/Qwen3-Embedding-8B` MRL 384d)

> Evaluasi menyeluruh terhadap implementasi `v0.6.3`–`v0.6.5`, telemetri daemon produksi (`127.0.0.1:10101`), probe retrieval langsung, serta perbandingan dengan literatur sumber primer *agent memory* dan *hybrid retrieval* (2009–2026) pada 3 Desember 2026.  
> Referensi kode utama: [hooks.rs](../../src/hooks.rs) · [search.rs](../../src/db/search.rs) · [graph.rs](../../src/db/graph.rs) · [embed.rs](../../src/embed.rs) · [distill.rs](../../src/distill.rs) · [memories.rs](../../src/db/memories.rs) · [llm.rs](../../src/llm.rs)  
> Status implementasi: P0 (prompt-hook relevance gate), P1 (semantic dedup distilasi), dan P2 (sinkronisasi dokumentasi) telah diimplementasikan pada `v0.6.6`.

---

## Ringkasan Eksekutif & Vonis

**Vonis Umum: Arsitektur inti sudah matang untuk pemakaian developer multi-klien harian, dengan satu celah presisi nyata di jalur *prompt-hook recall* (`UserPromptSubmit` / `PreInvocation`).**

Secara fondasi sistem, `0x1-ai-memory` `v0.6.5` berhasil membuktikan desain *single-binary local-first* dengan biaya distilasi sangat rendah (**rata-rata `$0,00037` per panggilan distilasi**; **`$0,511` total** untuk `1.378` siklus distilasi sepanjang masa), cakupan vektor `Qwen/Qwen3-Embedding-8B` MRL `384d` sebesar **100,0%** pada seluruh `895` memori aktif+pinned, reliabilitas worker tinggi (`0` `ERROR` pada `daemon.log`), serta sinkronisasi 4 klien AI sekaligus (`Claude Code`, `Codex CLI/App`, `Antigravity`, `OpenCode`) tanpa mismatch port.

Namun, audit langsung terhadap `v0.6.5` menemukan **dua fakta kritis yang sebelumnya tidak terlihat di benchmark offline**:

1. **Temuan Utama Live Probe — 6/6 (`100%`) *False Positive* pada Prompt Kasual/Off-Topic:**  
   Sejak `v0.6.3` ([`d9abc77`](../../src/hooks.rs#L152-L168)), hook `UserPromptSubmit`/`PreInvocation` ikut menjalankan query embedding mode `api` dengan timeout `350 ms`. Karena latensi inferensi `Qwen3-8B` terukur di **`131,1–213,2 ms` (cold)** dan **`2,4–3,9 ms` (warm cache)**, vektorisasi selalu berhasil di bawah batas `350 ms`. Masalahnya, threshold `best_dist < 0.85` di [`src/db/search.rs#L138-L140`](../../src/db/search.rs#L138-L140) masih memakai kalibrasi model lama `all-MiniLM-L6-v2`. Pada ruang vektor `Qwen3-8B` MRL `384d`, query kasual yang sama sekali tidak relevan menghasilkan jarak kosinus `0,3997–0,5470` — lolos jauh di bawah `0,85` — sehingga **setiap prompt kasual `>= 12` byte langsung menyuntikkan 3 memori acak** ke konteks model.
2. **Temuan Dokumentasi Usang (*Stale Doc*) di Audit Sebelumnya:**  
   Dokumen [`embedding-eval-qwen3-vs-minilm.md`](embedding-eval-qwen3-vs-minilm.md) (Ringkasan & §6.1) masih menyebut hook prompt mode `api` hanya memakai FTS5. Fakta kode `v0.6.3`–`v0.6.5` menunjukkan mode `api` kini aktif memakai semantic KNN via timeout `350 ms` + `QUERY_CACHE_CAP = 64`. Demikian pula [`ARCHITECTURE.md`](../ARCHITECTURE.md) §3 masih menyebut 3 klien di tabel `client_connections`, sedangkan daemon live kini melacak 4 klien termasuk `opencode`.

---

## 1. Audit Produksi & Kesiapan `v0.6.5` (Kode + Telemetri Live)

### 1.1 Status Daemon, Klien, Korpus, dan `usage_ledger`

Pengukuran langsung terhadap daemon aktif (`0x1-memory status --json`), agregat *read-only* basis data SQLite (`25,76 MB`), endpoint `/api/graph?limit=180`, dan seluruh `176` baris `~/.0x1-memory/daemon.log`:

| Dimensi Audit | Kondisi Teramati (`v0.6.5`) | Penilaian |
| --- | --- | --- |
| **Daemon & Autostart** | Versi `0.6.5` (`running: true`, `outdated: false`), bind lokal `127.0.0.1:10101`, macOS `launchd` LaunchAgent `enabled: true` | **Siap** |
| **Konektivitas Klien (`4/4`)** | `claude-code`, `codex`, `antigravity`, `opencode`: seluruhnya `detected: true`, `connected: true`, `port_mismatch: false`, port `10101` | **Siap** |
| **Cakupan Embedding** | `895 / 895` (`100,0%`) memori aktif+pinned (`894` `active` + `1` `pinned`) memakai signature aktif `api:<model>:384` | **Siap** |
| **Isolasi Vektor Lama** | `7` `superseded` + `5` `archived` bermigrasi ke `api:<model>:384`; `59` `superseded` lama (`local_onnx:all-MiniLM-L6-v2:384`) terisolasi penuh oleh `em.model_sig` | **Bersih** |
| **Komposisi Korpus** | `25` project (`0` `local_only`), `9` active sessions; `886` `project` + `9` `global` (`pattern`: 365, `decision`: 241, `architecture`: 125, `bugfix`: 94, `session_summary`: 44, `preference`: 26) | **Sehat** |
| **Asal Klien Memori** | `antigravity` (606), `claude-code` (268), `opencode` (9), `codex` (8), `mcp` (4) | **Cross-agent nyata** |
| **Reliabilitas `usage_ledger`** | `distill`: `1.378` `ok` (`$0,511`, ~`2.739` in / `156` out token/call) vs `4` `error` (**0,29%**); `embed`: `1.067` `ok` (`$0,00`, ~`139,9` token/call) vs `1` `error` (**0,09%**); `test`: `6` `ok` | **Sangat stabil** |
| **Telemetri Hari Ini** | `245` call (`158` distill `ok` `$0,0674`, `86` embed `ok`, `1` embed `error`), `40` `pending_raw_events`, `total_recalls`: **`3.742`** | **Rasio recall tinggi (4,18x/memori)** |
| **Knowledge Graph Live** | `/api/graph?limit=180`: `180` node, `467` edge (`174` `same_file`, `143` `same_session`, `80` `semantic_similar`, `70` `shared_tag`) | **Seimbang** |
| **Log Daemon (`176` baris)** | `31` `INFO`, `5` `WARN`, **`0` `ERROR`** (`4x` *Distillation failed (zero silent fallback)*, `1x` *API embedding failed; falling back to FTS5*) | **Zero silent fallback terjaga** |
| **Encrypted Sync Vault** | `enabled: false`, `encryption_enabled: false`, `last_sync_at: null` | **Belum aktif** (cadangan/sync belum jalan) |

### 1.2 Verifikasi Perubahan Kritis `v0.6.3`–`v0.6.5` di Kode Sumber

| Komponen | Lokasi Kode | Mekanisme Terverifikasi | Implikasi Operasional |
| --- | --- | --- | --- |
| **Prompt-Hook Bounded Semantic Recall** | [`src/hooks.rs#L145-L196`](../../src/hooks.rs#L145-L196) | Memotong prompt `300` char (`len >= 12`), mengizinkan embedding mode `api` bila `allow_ext \|\| is_local_embedding_base_url()` dalam batas `tokio::time::timeout(350ms)`, lalu query `limit: Some(3)` | Mengubah perilaku pra-`v0.6.3`: prompt hook kini benar-benar memakai vektor `Qwen3-8B` selama latency `<350 ms`, tetapi tanpa gate skor minimum |
| **Antigravity `PreInvocation` Dedup & Fix Panic** | [`src/hooks.rs#L17-L37,L120-L125,L542-L551`](../../src/hooks.rs#L17-L37) | `HookState` mendeduplikasi `PreInvocation` berdasarkan `(conversationId, prompt)` agar tidak menyuntik ulang per tool-step; `format_context_injection` memancarkan `injectSteps[{systemMessage:{systemMessage}}]` **tanpa `metadata`** | Mencegah *panic* hook caller Antigravity (`cannot convert string to message`) dan menghilangkan injeksi berulang di dalam satu turn |
| **Proteksi Budget Briefing & Handoff** | [`src/db/memories.rs#L1036-L1076`](../../src/db/memories.rs#L1036-L1076) | Urutan render: `Pinned` lebih dulu → `Handoff` dibatasi `buf.len() + remaining / 2` jika memori `project`/`global` ada → `Recent Project Memory` → `Global Preferences` | Memperbaiki bug di pra-`v0.6.5` (`3fec67c`) di mana *recent handoff sessions* dapat menghabiskan `session_start_token_budget` (450 token) sebelum memori proyek masuk |
| **Hybrid RRF + Adaptive KNN** | [`src/db/search.rs#L80-L231`](../../src/db/search.rs#L80-L231) | `RRF_K = 20.0`; FTS5 BM25 (`LIMIT 60`, bobot `1.0`) + `sqlite-vec` KNN (`k = 60`, bobot `1.05`, `best_dist < 0.85`, `max_dist = (best_dist + 0.22).min(0.85)`) + `LIKE` fallback (`LIMIT 40`, bobot `0.5`) + `pin_boost = 0.015` + `recency_boost = 0.005 * exp(-age_days/30)` | Memisahkan sinyal leksikal & semantik secara deterministik (`?explain=true` menampilkan rincian per-hit), namun `0.85` & `pin_boost = 0.015` terlalu longgar untuk prompt hook pada `Qwen3-8B` |
| **Query Cache & Gateway Compatibility** | [`src/embed.rs#L11,L152-L191,L319-L440`](../../src/embed.rs#L11) | `QUERY_CACHE_CAP = 64` (LRU dengan key `model_sig \0 endpoint \0 trimmed_scrubbed`), `ProviderHttp` timeout `15s`, truncation `4.000` char, `fit_to_dim` MRL `384d` + L2 norm client-side | Menghilangkan latensi HTTP pada query berulang (`~167 ms` → `~3 ms`) serta mencegah `HTTP 400` vLLM saat metadata HF `is_matryoshka` tidak di-override |
| **Zero-LLM Knowledge Graph** | [`src/db/graph.rs#L400-L446,L618-L650`](../../src/db/graph.rs#L400-L446) | Menghitung `semantic_similar` langsung dari `memories_vec` terfilter `active_model_sig`: ambang `0.72` (proyek sama/`global`) dan `0.80` (lintas proyek), top-3/node di graph | Menghasilkan `80` edge semantik bersih (`17,1%` dari `467` edge live) tanpa biaya LLM |
| **Distilasi & Dedup Leksikal** | [`src/distill.rs#L173-L297,L440-L467`](../../src/distill.rs#L173-L297) · [`src/llm.rs#L669-L732`](../../src/llm.rs#L669-L732) | Mengambil **hanya `12` memori proyek + `8` global terbaru** untuk konteks `existing_recent`; dedup lewat exact normalized title atau token Jaccard $\ge 0,75$ (kata $\ge 3$ char); backfill periodik `10` item/30s | Hemat token & stabil, namun **buta terhadap memori duplikat atau `supersedes_id` yang berumur lebih lama dari 12 item terbaru** |

---

## 2. Live Probe: Uji Tingkat *False Positive* Prompt Hook pada `Qwen3-8B` 384d

Untuk mengukur dampak langsung aktivasi embedding `api` di hook prompt sejak `v0.6.3`, dilakukan probe terhadap endpoint produksi `GET http://127.0.0.1:10101/api/memories?explain=true&limit=3&query=...` pada **6 query kasual/off-topic** (`>= 12` karakter, meniru percakapan yang seharusnya tidak memicu injeksi memori) dan **3 query teknis** yang relevan dengan domain repositori ini.

> Catatan sanitasi: seluruh angka di bawah berasal dari respons API live tanpa menyimpan atau mencetak judul, ringkasan, ID memori, ataupun nama workspace privat.

### 2.1 Hasil Uji Global (`Pass 1 Cold` vs `Pass 2 Warm`) & Project-Scoped (`Pass 3`)

| Query Uji | Latensi Cold / Warm (ms) | Total Kandidat (Global / Proj) | Top-1 Global (`score` · `fts` · `knn` · `dist`) | Top-1 Project-Scoped (`score` · `fts` · `knn` · `dist` · `pin`) | Injeksi Hook Terpicu? |
| --- | --- | --- | --- | --- | --- |
| **`casual_1`**: `"halo apa kabar hari ini"` | `213,2` / `2,9` | `60` / `60` | `0,054286` · `None` · `#1` · **`0,4204`** | `0,065638` · `None` · `#3` · `0,5218` · `0,015` | **YA (False Positive, 3 hit)** |
| **`casual_2`**: `"ok lanjutkan saja sekarang"` | `131,1` / `3,2` | `72` / `64` | `0,060106` · `#4` · `#52` · `0,5393` *(top-1 KNN: `0,4055`)* | `0,065638` · `None` · `#3` · `0,4941` · `0,015` | **YA (False Positive, 3 hit)** |
| **`casual_3`**: `"terima kasih banyak ya"` | `159,9` / `2,9` | `60` / `60` | `0,054286` · `None` · `#1` · **`0,3997`** | `0,054128` · `None` · `#1` · `0,5319` · `0,000` | **YA (False Positive, 3 hit)** |
| **`casual_4`**: `"weather forecast tomorrow morning"` | `209,3` / `3,9` | `60` / `60` | `0,053856` · `None` · `#1` · **`0,4929`** | `0,054238` · `None` · `#1` · `0,5270` · `0,000` | **YA (False Positive, 3 hit)** |
| **`casual_5`**: `"please format this json cleanly"` | `163,8` / `3,4` | `103` / `83` | `0,090758` · `#1` · `#7` · `0,4853` | `0,092023` · `#7` · `#10` · `0,5470` · `0,015` | **YA (False Positive, 3 hit)** |
| **`casual_6`**: `"tolong buatkan fungsi sort array"` | `162,0` / `2,7` | `82` / `67` | `0,097281` · `#2` · `#2` · `0,4468` *(min dist `#2`: `0,4337`)* | `0,101764` · `#1` · `#1` · `0,4693` · `0,000` | **YA (False Positive, 3 hit)** |
| **`tech_1`**: `"sqlite-vec cosine distance threshold hybrid search"` | `197,4` / `2,7` | `91` / `54` | `0,102442` · `#1` · `#1` · **`0,2752`** | `0,102442` · `#1` · `#1` · **`0,2752`** · `0,000` | **YA (True Positive)** |
| **`tech_2`**: `"antigravity hook injectSteps metadata panic"` | `149,3` / `2,9` | `109` / `83` | `0,102605` · `#1` · `#1` · **`0,2547`** | `0,085812` · `#2` · `#9` · `0,3830` · `0,000` | **YA (True Positive)** |
| **`tech_3`**: `"konfigurasi embedding endpoint openrouter"` | `141,9` / `2,4` | `96` / `46` | `0,100076` · `#1` · `#2` · **`0,2224`** *(rank-1 KNN: **`0,1888`**)* | `0,100076` · `#1` · `#2` · **`0,2224`** · `0,000` | **YA (True Positive)** |

### 2.2 Anatomi 3 Akar Masalah di Balik *False Positive* `6/6`

1. **Ketidakcocokan Threshold `best_dist < 0.85` untuk `Qwen3-8B` 384d:**  
   Evaluasi sebelumnya ([`embedding-eval-qwen3-vs-minilm.md`](embedding-eval-qwen3-vs-minilm.md) §4C) telah membuktikan bahwa baseline kosinus pasangan negatif pada `Qwen3-8B` 384d tanpa prefix `Instruct:` bergeser naik jauh ke median `0,413` (`distance = 0,587`) dan p95 `0,555` (`distance = 0,445`), dibanding `all-MiniLM-L6-v2` (`neg_med = 0,109` / `distance = 0,891`). Akibatnya:
   - Seluruh `6/6` query kasual memiliki `best_dist` antara **`0,3997`–`0,4929`** (global) dan **`0,4693`–`0,5470`** (project-scoped) — selalu jauh lebih kecil dari `0,85`, sehingga `sqlite-vec` mengembalikan kuota penuh `k = 60` kandidat acak dan menumpuk skor RRF `~0,050–0,054`.
   - Sebaliknya, pada 3 query teknis relevan, jarak terkuat berada di **`0,1888–0,2752`** (kosines `0,725–0,811`), menciptakan celah pemisahan yang jelas di rentang `distance ≈ 0,35–0,40`.
2. **Kebocoran Operator `OR` & Celah `FTS_STOPWORDS` (`126` kata):**  
   Di [`src/db/search.rs#L516-L555`](../../src/db/search.rs#L516-L555), kata percakapan umum yang tidak ada di `FTS_STOPWORDS` (misalnya `"ok"`, `"lanjutkan"`, `"please"`, `"cleanly"`, `"tolong"`, `"buatkan"`, `"fungsi"`) ikut dipancarkan dengan operator **`OR`**. Satu kemunculan kata `"ok"` atau `"json"` di dalam `content` sebuah memori langsung memberi skor FTS5 `~0,048` + `knn_dist ~0,45–0,54` = skor total `0,09–0,10` (`casual_5`, `casual_6`)! Selain itu, baris `L538-L542` (`if filtered.is_empty() { deduped }`) justru mengembalikan semua stopword jika seluruh prompt terdiri atas stopword.
3. **Absennya Gate Hook & Dominasi `pin_boost = 0.015`:**  
   [`src/hooks.rs#L178`](../../src/hooks.rs#L178) langsung menyuntikkan hingga 3 memori selama `!hits.is_empty()` dan memanggil `db.record_memory_recalls(&ids, &client)`. Lebih jauh, dengan `RRF_K = 20.0`, tambahan `pin_boost = 0.015` bernilai **30% dari skor rank-1 KNN murni (`0,0500`)** dan lebih besar daripada selisih rank-1 vs rank-10 FTS (`0,0476 - 0,0333 = 0,0143`). Akibatnya pada Pass 3, memori `pinned` yang sama masuk ke top-3 pada **5 dari 6** query kasual (bahkan saat jarak vektornya `0,6015` / $\cos = 0,3985$) walaupun memori `pinned` tersebut sudah disuntikkan di `SessionStart` — memperparah inflasi `total_recalls` (`3.742` vs `895` memori) dan menambah *noise token* di setiap giliran percakapan.

---

## 3. Perbandingan Sumber Primer vs SOTA Agent Memory & Retrieval (2025–2026)

### 3.1 Matriks Perbandingan Arsitektur

| Sistem & Sumber Primer | Model Penyimpanan & Indeks | Mekanisme Update / Konflik | Protokol Konteks & Retrieval | Latensi & Overhead | Keterbatasan vs `0x1-ai-memory` |
| --- | --- | --- | --- | --- | --- |
| **`0x1-ai-memory` (`v0.6.5`)** | 1 biner Rust: SQLite WAL + FTS5 (`unicode61`) + `sqlite-vec` (`vec0` 384d MRL `Qwen3-8B`) + graf derived zero-LLM | Distilasi stateless 1x/turn (`<=2` memori) + `supersedes_id` (konteks 20 item terbaru) + dedup Jaccard $\ge 0,75$ | Push `SessionStart` (`~450` tok) + Prompt Hook `limit=3` (`350ms` cap) + Pull 5 MCP tools (`search`, `get`, `timeline`, `save`, `update`) | Query warm **`2,4–3,9 ms`**; cold **`131–213 ms`**; distill **`$0,00037`**/call | Prompt hook belum memakai threshold ketat untuk `Qwen3` 384d; dedup belum cek kesamaan vektor ke memori lama (`>12` terbaru) |
| **Mem0** ([arXiv:2504.19413](https://arxiv.org/abs/2504.19413) · [mem0ai/mem0](https://github.com/mem0ai/mem0)) | Vector store + optional Graph store (`Mem0g`) lewat Python/TS SDK | LLM phase-2 eksplisit per fakta kandidat: **`ADD` / `UPDATE` / `DELETE` / `NOOP`** terhadap top-K memori relevan | Retrieve fakta terstruktur ke prompt (`66,9%` base / `68,4%` graph pada LOCOMO) | p95 **`~1,44 s`** (vs `~17,12 s` full-context); hemat `>90%` token | Jauh lebih mahal & lambat pada jalur sinkron; butuh stack Python/JS & DB terpisah; tidak punya native hook 4 IDE coding |
| **Zep / Graphiti** ([arXiv:2501.13956](https://arxiv.org/abs/2501.13956) · [getzep/graphiti](https://github.com/getzep/graphiti)) | Temporal Knowledge Graph (Neo4j / FalkorDB / Neptune) + Episodes → Entities → Communities | **Bi-temporal edge**: system time (`created_at`/`expired_at`) + valid time (`valid_at`/`invalid_at`) tanpa menimpa sejarah | Hybrid semantic + BM25 + graph traversal (`94,8%` DMR; hingga `+18,5%` LongMemEval, `-90%` latency) | Butuh server graph DB + multiple LLM extraction calls per episode | Overkill untuk memori coding lokal single-dev; ketergantungan Neo4j/FalkorDB mematahkan prinsip *single binary* |
| **Letta / MemGPT** ([arXiv:2310.08560](https://arxiv.org/abs/2310.08560) · [letta-ai/letta](https://github.com/letta-ai/letta)) | Hierarki ala OS: **Core Memory** (*Memory Blocks* in-context) + Recall + Archival Storage + MemFS | Agen memanggil tool sendiri (`core_memory_append`/`replace`) + background *sleeptime* consolidation | Memory blocks selalu ada di system prompt; archival diakses lewat paging tool | Terikat ke runtime/agent loop Letta | Tidak dapat bertindak sebagai daemon memori pasif bersama di bawah Claude Code, Codex CLI, Antigravity, dan OpenCode sekaligus |
| **Claude Code Native Memory** ([code.claude.com/docs/en/memory](https://code.claude.com/docs/en/memory)) | File Markdown (`CLAUDE.md` + `~/.claude/projects/<cwd>/memory/MEMORY.md`) | Diedit manual (`/memory`) atau ditulis sendiri oleh Claude per repo | Memuat `CLAUDE.md` penuh + `200` baris / `25 KB` pertama `MEMORY.md` di awal sesi | Nol latency daemon (`file read`), tapi hanya prefix file | Terisolasi hanya untuk Claude Code lokal; tanpa pencarian hibrid BM25+vektor, tanpa handoff lintas agen, tanpa enkripsi sync vault |

### 3.2 Analisis Teknis per Pilar Literatur Primer

1. **`Qwen3-Embedding-8B` MRL 384d vs `Qwen3-Reranker`** ([arXiv:2506.05176](https://arxiv.org/abs/2506.05176), [QwenLM/Qwen3-Embedding](https://github.com/QwenLM/Qwen3-Embedding)):  
   - Keluarga `Qwen3-Embedding` (`0.6B` 1024d, `4B` 2560d, `8B` 4096d) dilatih pada konteks hingga `32K` token dengan dukungan MRL. Keluarga `Qwen3-Reranker` (`0.6B`/`4B`/`8B`) memakai arsitektur *generative cross-encoder* (menilai probabilitas logit token biner `Yes`/`No` hingga `32.768` token).  
   - Untuk korpus lokal `<5.000` memori di mana bi-encoder `Qwen3-8B` MRL `384d` + FTS5 sudah menghasilkan `91,7%` Recall@1 dan `0,944` MRR@10 (`embedding-eval-qwen3-vs-minilm.md`), cross-encoder `Qwen3-Reranker` (sekalipun `0.6B` di GPU terpisah) harus melakukan forward pass untuk setiap pasang `(query, doc_k)` sehingga melampaui anggaran hook `350 ms` bila dijalankan per prompt, sementara *gain* MRR di korpus sub-1.000 memori bersifat marginal.
   - Laporan resmi `Qwen3-Embedding` mencatat penurunan `1%–5%` tanpa prefix `Instruct:`; pada dimensi `384d` MRL, ketiadaan `Instruct:` ternyata membuat skor kosinus negatif lebih padat (`neg_p95 = 0,555` / `distance = 0,445`), sehingga kalibrasi *cutoff* jarak jauh lebih menentukan daripada menambah reranker.

2. **RRF `k = 20` vs Standar Cormack, Clarke & Buettcher (`k = 60`, SIGIR 2009)** ([cormacksigir09-rrf.pdf](https://plg.uwaterloo.ca/~gvcormac/cormacksigir09-rrf.pdf)):  
   - Paper SIGIR '09 (hal. 758–759) menetapkan $\text{RRFscore}(d) = \sum_{r \in R} \frac{1}{k + r(d)}$ dengan $k = 60$ sebagai nilai optimal pada koleksi skala besar TREC untuk mencegah satu sistem yang menghasilkan *outlier* di rank-1 mendominasi penggabungan.
   - Dengan memilih **`RRF_K = 20.0`** ([`src/db/search.rs#L86`](../../src/db/search.rs#L86)), `0x1-ai-memory` menghasilkan kurva peluruhan lebih curam: selisih rank-1 vs rank-10 pada satu kanal adalah **`-30,0%`** (`0,0476` → `0,0333`) dibanding **`-12,8%`** pada $k=60$ (`0,0164` → `0,0143`). Untuk pencarian korpus kecil (`<10K`) dengan `limit=3`, $k=20$ memberi pemisahan top-3 lebih tegas, tetapi menuntut skala `pin_boost` disesuaikan agar `0,015` tidak menyalip perbedaan antara rank-1 dan rank-10!

3. **Context Engineering & *Context Rot*** ([Anthropic Engineering](https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents)):  
   - Anthropic menekankan bahwa *attention budget* bersifat terbatas dan recall menurun seiring bertambahnya token (*context rot* / *lost in the middle*), sehingga praktik terbaiknya adalah menyuntikkan **"smallest set of high-signal tokens"** ditambah mekanisme *progressive disclosure* / *structured note-taking*.  
   - `0x1-ai-memory` sudah menerapkan pola ini dengan sangat rapi pada `SessionStart` (`~450` token) dan 5 MCP tools (~500 token total definisi di [`src/mcp.rs#L13-L120`](../../src/mcp.rs#L13-L120)). Namun **kebocoran 6/6 *false positive* di prompt hook** pada §2 bertentangan langsung dengan disiplin *high-signal curation* ini karena menyisipkan 3 ringkasan memori yang tidak relevan ke setiap prompt kasual.

4. **Skalabilitas `sqlite-vec` (`v0.1.9`)** ([asg017/sqlite-vec](https://github.com/asg017/sqlite-vec), [alexgarcia.xyz/sqlite-vec](https://alexgarcia.xyz/sqlite-vec/)):  
   - Di `Cargo.lock`, biner ini mengompilasi `sqlite-vec 0.1.9` (`vec0` virtual table `float[384] distance_metric=cosine`, [`src/db/mod.rs#L177-L180`](../../src/db/mod.rs#L177-L180)).  
   - `vec0` menjalankan **brute-force linear scan** ($O(N)$) yang dipercepat instruksi **SIMD** (NEON di Apple Silicon ARM64, AVX/AVX2 di x86-64) dan mendukung *pre-filtering* `memory_rowid IN (...)` serta kolom metadata/partition key (sejak `v0.1.6`). Pada skala korpus saat ini (`966` vektor `384d` ≈ `1,5 MB` payload float32), satu query hybrid penuh hanya memakan **`1,6–3,9 ms`** (warm cache). Berdasarkan dokumentasi & profil *brute-force SIMD* `sqlite-vec`, arsitektur ini tetap sub-50 ms hingga kisaran puluhan–ratusan ribu vektor — jauh melampaui kebutuhan memori personal seorang developer (`~1.000–20.000` memori/tahun).

---

## 4. Rekomendasi Terkalibrasi (Filter Ponytail — Dampak vs Kompleksitas)

### 4.1 Apa yang Sudah Kompetitif / Layak Dipertahankan Tanpa Ubah
- **Arsitektur *Single Rust Binary* + SQLite WAL + FTS5 + `sqlite-vec` `384d` MRL:** kombinasi latensi `~2–4 ms` (warm) / `~160 ms` (cold `Qwen3-8B`), biaya `$0,00037`/distilasi, dan `0` runtime eksternal tetap unggul secara operasional dibanding Mem0/Graphiti untuk pemakaian lokal multi-klien.
- **Boundary Keamanan & *Zero Silent Fallback*:** redaksi deterministik sebelum persistensi/API, isolasi `embedding_base_url`/`embedding_api_key`, penghormatan `local_only`, dan pencegahan *subscription drain* berjalan tanpa cacat di produksi.
- **Briefing `SessionStart` & 5 MCP Tools:** pemisahan `Pinned` → `Handoff` (maks 50% sisa budget) → `Project` → `Global` serta penjangkaran waktu (`src/clock.rs`) sudah sesuai prinsip *progressive disclosure*.

### 4.2 Perbaikan Nyata Berdampak Tinggi (Terurut Prioritas)

| Prioritas | Celah Terbukti | Solusi Minimalis (Ponytail-Safe) | Dampak yang Diukur / Diharapkan |
| --- | --- | --- | --- |
| **P0** | **False-positive prompt hook 6/6 (`100%`)** di [`src/hooks.rs#L169-L195`](../../src/hooks.rs#L169-L195) + [`src/db/search.rs#L138-L142,L538-L554`](../../src/db/search.rs#L138-L142) | 1) Di jalur **prompt hook saja** (bukan `memory_search` eksplisit), saring hasil `hits` dengan gate relevansi ketat: butuh kecocokan leksikal (`fts_rank.is_some()`) **atau** jarak vektor kuat (`knn_distance <= 0.36`, sejajar antara `tech` max `0.275–0.383` dan `casual` min `0.3997`);<br>2) Perluas `FTS_STOPWORDS` untuk kata percakapan umum (`ok`, `oke`, `tolong`, `buatkan`, `fungsi`, `please`, `cleanly`, `thanks`, `makasih`) dan hapus fallback `if filtered.is_empty() { deduped }` pada prompt hook;<br>3) Turunkan atau abaikan `pin_boost` di prompt hook karena `Pinned` **sudah disuntikkan di `SessionStart`**. | Menghilangkan ~`100%` injeksi prompt kasual tanpa mengorbankan query teknis (`tech_1`–`tech_3`), menghemat token konteks setiap turn, dan menghentikan inflasi palsu `memory_recall_stats` |
| **P1** | **Dedup & `supersedes_id` buta terhadap memori berumur `>12` item terbaru** ([`src/distill.rs#L173-L264`](../../src/distill.rs#L173-L264)) | Tambahkan 1 lookup hybrid atau cek `memories_vec` terhadap kandidat baru hasil distilasi sebelum `create_memory_with_vector`: bila ada memori aktif di proyek yang sama dengan `cos_sim >= 0.86` (`distance <= 0.14`) yang tidak ikut di `existing_recent(12)`, masukkan ke daftar konteks atau tolak duplikat identik | Mencegah pembengkakan korpus menuju `>2.000` item berulang saat developer menyentuh ulang fitur lama berminggu-minggu kemudian |
| **P2** | **Dokumentasi usang (*stale doc*)** | Perbarui [`embedding-eval-qwen3-vs-minilm.md`](embedding-eval-qwen3-vs-minilm.md) (§Ringkasan & §6.1) agar mencerminkan `350ms` cached API embedding di `hooks.rs` sejak `v0.6.3`, dan perbarui [`ARCHITECTURE.md`](../ARCHITECTURE.md) §3 (`client_connections` kini mencakup `opencode`) | Menjaga kesesuaian dokumen riset dengan perilaku biner `v0.6.5` |
| **P3** | **Sync vault mati (`enabled: false`)** | Aktifkan `0x1-memory sync init <private-repo> --encrypt` untuk backup terenkripsi `age` lintas mesin (mengingat 895 memori bernilai `0,51 USD` distilasi + konteks kerja berbulan-bulan belum direplikasi ke remote) | Ketahanan data bila SSD/mesin utama rusak, tetap `local_only`-safe |

### 4.3 Explicit Non-Goals (YAGNI — Jangan Dibangun)
1. **Jangan tambahkan `Qwen3-Reranker` cross-encoder:** Di bawah `5.000` memori, tambahan model reranker `0.6B–8B` menambah kompleksitas serving dan latensi yang bertentangan dengan batas `350 ms` hook tanpa peningkatan berarti di atas `0,944` MRR@10.
2. **Jangan bangun LLM GraphRAG / *Bi-Temporal Ontology* (Neo4j/Graphiti) atau LLM `ADD/UPDATE/DELETE/NOOP` per-item ala Mem0:** Mengganti graf SQLite zero-LLM (`80` edge semantik live gratis) dengan graph DB eksternal atau memanggil LLM tambahan di setiap write menaikkan latensi ke `~1,4 s` p95 dan menggerogoti target biaya ultra-hemat `$0,00037`/distilasi.
3. **Jangan migrasikan `sqlite-vec` ke Qdrant/Milvus/Chroma:** Latensi query warm saat ini hanya `1,6–3,9 ms`; *vector DB* terpisah merusak proposisi nilai utama `0x1-ai-memory` sebagai satu biner Rust tanpa sidecar.
4. **Jangan tanamkan agent loop otonom di dalam daemon memori:** Biarkan `0x1-memory` tetap sebagai daemon konteks pasif + 5 MCP tools deterministik.

---

## Sumber Primer & Referensi Kode yang Diverifikasi

- **Qwen3-Embedding & Reranker**:
  - Technical Report (Zhang et al., 2025): `https://arxiv.org/abs/2506.05176`
  - Repositori resmi: `https://github.com/QwenLM/Qwen3-Embedding`
- **Reciprocal Rank Fusion (RRF)**:
  - Cormack, Clarke & Büttcher (SIGIR 2009, hal. 758–759), *"Reciprocal Rank Fusion outperforms Condorcet and individual Rank Learning Methods"*: `https://plg.uwaterloo.ca/~gvcormac/cormacksigir09-rrf.pdf`
- **Context Engineering & Claude Code Native Memory**:
  - Anthropic Engineering, *"Effective context engineering for AI agents"*: `https://www.anthropic.com/engineering/effective-context-engineering-for-ai-agents`
  - Claude Code Memory Docs: `https://code.claude.com/docs/en/memory`
- **Sistem Memori Agen Pembanding**:
  - Mem0 (`arXiv:2504.19413`): `https://arxiv.org/abs/2504.19413` · `https://github.com/mem0ai/mem0`
  - Zep / Graphiti (`arXiv:2501.13956`): `https://arxiv.org/abs/2501.13956` · `https://github.com/getzep/graphiti`
  - Letta / MemGPT (`arXiv:2310.08560`): `https://arxiv.org/abs/2310.08560` · `https://github.com/letta-ai/letta`
- **`sqlite-vec` (`v0.1.9` di `Cargo.lock`)**:
  - Repositori & Dokumentasi resmi: `https://github.com/asg017/sqlite-vec` · `https://alexgarcia.xyz/sqlite-vec/`
- **Dokumen & Kode Sumber `0x1-ai-memory`**:
  - [`docs/research/embedding-eval-qwen3-vs-minilm.md`](embedding-eval-qwen3-vs-minilm.md) · [`docs/research/client-integrations.md`](client-integrations.md) · [`docs/ARCHITECTURE.md`](../ARCHITECTURE.md)
  - [`src/hooks.rs`](../../src/hooks.rs) · [`src/db/search.rs`](../../src/db/search.rs) · [`src/db/graph.rs`](../../src/db/graph.rs) · [`src/embed.rs`](../../src/embed.rs) · [`src/distill.rs`](../../src/distill.rs) · [`src/db/memories.rs`](../../src/db/memories.rs) · [`src/llm.rs`](../../src/llm.rs) · [`src/mcp.rs`](../../src/mcp.rs) · [`src/server.rs`](../../src/server.rs)
