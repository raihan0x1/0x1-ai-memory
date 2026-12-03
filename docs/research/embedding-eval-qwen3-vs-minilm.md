# Evaluasi Embedding: `Qwen/Qwen3-Embedding-8B` (MRL 384d) vs `all-MiniLM-L6-v2` Lokal (`AllMiniLML6V2Q`)

> Sumber primer model, runtime vLLM/FastEmbed, dan kode `0x1-ai-memory` (`v0.6.1+`) serta benchmark korpus produksi dievaluasi pada 2 Desember 2026. [Konfigurasi embedding](../../src/config.rs#L129-L132) · [Pipeline embed](../../src/embed.rs#L27-L393) · [Skema `vec0`](../../src/db/mod.rs#L175-L229)

## Ringkasan & Keputusan

**Keputusan: GO — pertahankan LLM OpenRouter + pindahkan embedding ke gateway `Qwen/Qwen3-Embedding-8B` (MRL 384d).**  
Pemotongan Matryoshka Representation Learning (MRL) menjadi 384 dimensi di `fit_to_dim` terbukti bukan sekadar penghematan storage: pada evaluasi head-to-head terhadap 84 memori aktif dan 24 query uji (Bahasa Indonesia, campuran ID/EN, konseptual Inggris, dan fakta panjang di ekor dokumen), **`qwen3_384_raw` mengungguli `minilm_384` di seluruh metrik utama (`91,7%` vs `83,3%` Recall@1; `0,944` vs `0,868` MRR@10) sekaligus mempertahankan 100% Recall@1 dan 100,3% MRR@10 dari vektor penuh `4096` dimensi**, meski ukuran vektornya kurang dari `10%` dimensi asli (`384 / 4096 = 9,375%`).

Kompromi utamanya bersifat latensi & kalibrasi hook: inferensi HTTP remote (`148,2 ms` p50 / `280,5 ms` p95 per query) ~17x lebih lambat dibanding CPU ONNX lokal (`8,53 ms` p50). Sejak `v0.6.3`, hook `UserPromptSubmit`/`PreInvocation` ikut memakai embedding `api` dengan batas waktu `350 ms` dan LRU cache 64 entri (`src/hooks.rs:152-168`), dan sejak `v0.6.6` disaring oleh gate relevansi terkalibrasi per model (lihat [audit sistem `v0.6.5`](system-maturity-and-qwen3-audit.md)), melengkapi peningkatan penuh di MCP `memory_search`, `/api/memories`, Knowledge Graph, dan backfill latar belakang.

| Konfigurasi | Recall@1 | Recall@3 | Recall@5 | MRR@10 | `A_id` (R@1 / MRR) | `D_longtail` (R@5 / MRR) | Pass `distance < 0,85` | Latensi Query p50 / p95 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `minilm_384` (`AllMiniLML6V2Q`) | 83,3% | 91,7% | 91,7% | 0,868 | 66,7% / 0,722 | 83,3% / 0,750 | 90,2% | **8,53 ms / 10,61 ms** |
| **`qwen3_384_raw` (implementasi aktif)** | **91,7%** | **95,8%** | **95,8%** | **0,944** | **100,0% / 1,000** | 83,3% / **0,778** | **100,0%** | 148,2 ms / 280,5 ms |
| `qwen3_384_instruct` (`Query: `) | 91,7% | 95,8% | 95,8% | 0,937 | 100,0% / 1,000 | 83,3% / 0,746 | 100,0% | — |
| `qwen3_384_canon` (`Query:` tanpa spasi) | 91,7% | 91,7% | 95,8% | 0,934 | — | — | 100,0% | — |
| `qwen3_4096_raw` (batas atas non-MRL) | 91,7% | 95,8% | 100,0% | 0,941 | 100,0% / 1,000 | 100,0% / 0,764 | 100,0% | — |
| `qwen3_4096_instruct` (`Query: `) | 91,7% | 100,0% | 100,0% | 0,944 | 100,0% / 1,000 | 100,0% / 0,778 | 100,0% | — |

---

## 1. Perbandingan Spesifikasi Sumber Primer

| Aspek | `AllMiniLML6V2Q` (`all-MiniLM-L6-v2`) | `Qwen/Qwen3-Embedding-8B` | Implikasi untuk `0x1-ai-memory` |
| --- | --- | --- | --- |
| **Backbone & Parameter** | 6-layer BERT (`MiniLM-L6-H384`), **22.713.216** param F32 (~22,7M) ([HF `sentence-transformers`](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/raw/main/README.md), [HF API](https://huggingface.co/api/models/sentence-transformers/all-MiniLM-L6-v2)) | Causal decoder-only Transformer (`Qwen3ForCausalLM`, 36 layer), **7.567.295.488** param BF16 (~333x lebih besar) ([HF `Qwen3-Embedding-8B`](https://huggingface.co/Qwen/Qwen3-Embedding-8B/raw/main/README.md), [arXiv:2506.05176](https://arxiv.org/html/2506.05176v3)) | Kapasitas semantik & pengetahuan istilah teknis/kode jauh lebih tinggi pada `Qwen3-Embedding-8B`. |
| **Pooling & Normalisasi** | Attention-masked **mean pooling** + L2 norm → 384d ([`1_Pooling/config.json`](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/raw/main/1_Pooling/config.json), `fastembed-7.8.0/src/text_embedding/impl.rs:155`) | **Last-token `[EOS]` pooling** (`padding_side='left'`) + L2 norm → 4096d native ([`1_Pooling/config.json`](https://huggingface.co/Qwen/Qwen3-Embedding-8B/raw/main/1_Pooling/config.json), [arXiv §2](https://arxiv.org/html/2506.05176v3)) | Keduanya menghasilkan vektor unit untuk `distance_metric=cosine`. |
| **Cakupan Bahasa & Kode** | `language: en`, kosakata WordPiece Inggris uncased 30.522 token; dilatih ~1,17 miliar pasangan kalimat Inggris ([HF card](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/raw/main/README.md)) | **100+ bahasa** (secara eksplisit mencantumkan **Indonesian** di rumpun Austronesia) + bahasa pemrograman ([`QwenLM/Qwen3-Embedding`](https://raw.githubusercontent.com/QwenLM/Qwen3-Embedding/main/README.md)) | `MiniLM` mengalami fragmentasi subword berat pada query Bahasa Indonesia; `Qwen3` menanganinya secara native. |
| **Skor Publikasi Resmi** | SBERT En: **68,06** Sentence Embeddings, **49,54** Semantic Search ([SBERT table](https://raw.githubusercontent.com/huggingface/sentence-transformers/main/docs/_static/html/models_en_sentence_embeddings.html)) | MMTEB Multilingual **70,58** (Peringkat #1 saat rilis 5 Jun 2025), MTEB En v2 **75,22**, MTEB Code **80,68** ([arXiv Tabel 2–3](https://arxiv.org/html/2506.05176v3)) | Unggul jauh di skenario multibahasa dan pencarian kode/arsitektur. |
| **Batas Konteks & Truncation** | Fine-tuned di **128** token; SBERT set `max_seq_length: 256` wordpiece; `fastembed-7.8.0` memakai `DEFAULT_MAX_LENGTH = 512` karena `src/embed.rs:99-101` tidak memanggil `.with_max_length()`, setelah potongan awal **2.000 karakter** (`src/embed.rs:247`) ([`sentence_bert_config.json`](https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2/raw/main/sentence_bert_config.json)) | **32K** terdokumentasi (`max_position_embeddings: 40960`, eval resmi `8192`); gateway target mengonfigurasi `max_model_len: 5120`; `0x1-ai-memory` memotong input API ke **4.000 karakter** (`src/embed.rs:278`) | `0x1-ai-memory` otomatis menjaga input tetap di bawah batas `5120` token gateway, sementara `Qwen3` masih menangkap ekor memori panjang tanpa degradasi 128-token training limit seperti `MiniLM`. |
| **Kuantisasi / Runtime** | `Xenova/all-MiniLM-L6-v2` INT8 `model_quantized.onnx` (**22,97 MB** vs 90,39 MB FP32) dengan `QuantizationMode::Dynamic` yang **menolak batching** (`fastembed-7.8.0/src/text_embedding/impl.rs:230,339-358`) | BF16 penuh di server GPU vLLM (`PoolingBaseServing`) | `0x1-ai-memory` memanggil ONNX satu item (`vec![input]`, [`src/embed.rs#L255`](../../src/embed.rs#L255)) sehingga kompatibel dengan dynamic INT8. |
| **Dukungan MRL (`384d`)** | Native 384d | Mendukung MRL **32–4096d** via prefix slice `embeddings[:, :d]` + L2 norm (`qwen3_embedding_model.py:87-91`) | **Celah sumber primer**: Qwen tidak memublikasikan skor ablasi MRL pada `384d`; studi ini menutup celah tersebut secara empiris. |

---

## 2. Mengapa Client-Side `fit_to_dim` Tepat untuk Gateway vLLM (HTTP 400 Finding)

Saat gateway diuji langsung dengan `POST /v1/embeddings` sambil mengirim `"dimensions": 384`, server mengembalikan **`HTTP 400 Bad Request`**. Analisis kode sumber vLLM menjelaskan penyebabnya secara pasti:

1. Di vLLM (`vllm/entrypoints/pooling/embed/protocol.py:49-54` → `vllm/pooling_params.py:235-264`), parameter `dimensions` memicu validasi `model_config.is_matryoshka`.
2. `vllm/config/model.py:2340-2343` menetapkan `is_matryoshka = bool(matryoshka_dimensions) or bool(hf_config.is_matryoshka)`. Bila bernilai `False` (atau `384` tidak terdaftar di `matryoshka_dimensions`), vLLM melempar `VLLMValidationError` yang dipetakan menjadi **HTTP 400 (`BadRequestError`)** (`error_response.py:37-40`).
3. Berkas [`Qwen/Qwen3-Embedding-8B/config.json`](https://huggingface.co/Qwen/Qwen3-Embedding-8B/raw/main/config.json) resmi **tidak menyertakan** field `is_matryoshka` maupun `matryoshka_dimensions` (dokumen vLLM `docs/models/pooling_models/embed.md` L510 juga menegaskan belum ada standar metadata HF untuk MRL). Tanpa override eksplisit di server (`--hf-overrides '{"is_matryoshka": true}'`), request berisi `"dimensions"` pasti ditolak `400`.
4. Implementasi [`src/embed.rs#L324-L326`](../../src/embed.rs#L324-L326) dan [`fit_to_dim`](../../src/embed.rs#L378-L393) hanya mengirim `"dimensions": 384` untuk model `text-embedding-3*`, lalu memotong prefix `raw[..384]` + L2-normalisasi di klien — **identik secara matematis dengan `EmbeddingPoolerHead` vLLM (`heads.py:97-110`) maupun evaluasi resmi Qwen (`qwen3_embedding_model.py:87-91`)**. Kompromisnya hanyalah payload respons HTTP mentransfer `4096` float alih-alih `384` sebelum disimpan ke `memories_vec`.

---

## 3. Metodologi Evaluasi Empiris

### Korpus & Query Uji (Anonim)
- **Korpus nyata terstratifikasi (`N = 84` memori aktif)** diambil read-only dari database memori produksi lintas **10 workspace/project** yang mencakup seluruh **6 tipe memori**: `decision` (20), `architecture` (14), `pattern` (13), `preference` (13), `session_summary` (13), `bugfix` (11).
- **Distribusi panjang teks (`title + summary + content`)**: minimum `399` karakter, median `737` karakter, maksimum `3.305` karakter (menyertakan `18` memori panjang `>900` karakter untuk menguji ekor dokumen).
- **24 query uji terstruktur** (4 kategori × 6 query, tanpa menyalin judul verbatim, dipetakan ke 1–3 ID memori ground-truth terverifikasi):
  - **Kategori A (`A_id`)**: Query Bahasa Indonesia murni menuju memori berbahasa Inggris/campuran (menguji *cross-lingual recall*).
  - **Kategori B (`B_mixed`)**: Query developer sehari-hari berbahasa campuran Indonesia + istilah teknis/simbol.
  - **Kategori C (`C_conceptual`)**: Parafrasa konseptual Bahasa Inggris dengan minim kata kunci identik.
  - **Kategori D (`D_longtail`)**: Fakta spesifik yang berada di bagian ekor dokumen panjang (`>950` karakter).

### Konfigurasi yang Dibandingkan
1. `minilm_384`: Biner Rust terisolasi memakai `fastembed 7.8.0` (`EmbeddingModel::AllMiniLML6V2Q`) dan cache lokal `~/.0x1-memory/models`, potongan `2.000` karakter dan `batch_size = None` (identik dengan [`src/embed.rs#L99-L101,L247,L255`](../../src/embed.rs#L99-L101)).
2. `qwen3_384_raw`: Endpoint gateway OpenAI-compatible (`/embeddings`, model `Qwen/Qwen3-Embedding-8B`, potongan `4.000` karakter) → `fit_to_dim(384)`, query mentah tanpa instruksi (perilaku produksi saat ini).
3. `qwen3_384_instruct` & `qwen3_384_canon`: Sama dengan `qwen3_384_raw`, tetapi query diawali prefix resmi Qwen3 hanya pada sisi query (`Instruct: Given a software engineering memory search query, retrieve relevant past technical memories, architectural decisions, patterns, and bugfixes\nQuery:` baik dengan spasi maupun tanpa spasi sesuai [`config_sentence_transformers.json`](https://huggingface.co/Qwen/Qwen3-Embedding-8B/raw/main/config_sentence_transformers.json)); dokumen tetap tanpa prefix.
4. `qwen3_4096_raw` & `qwen3_4096_instruct`: Vektor penuh `4096` dimensi L2-normalisasi untuk mengukur rasio retensi MRL `384d`.

---

## 4. Hasil Benchmark & Analisis Mendalam

### A. Akurasi per Kategori (`Recall@1` / `Recall@5` / `MRR@10`)

| Kategori (6 query/kat) | `minilm_384` | `qwen3_384_raw` | `qwen3_384_instruct` | `qwen3_4096_raw` | `qwen3_4096_instruct` |
| --- | --- | --- | --- | --- | --- |
| **A. Bahasa Indonesia (`A_id`)** | 66,7% / 83,3% / 0,722 | **100,0% / 100,0% / 1,000** | **100,0% / 100,0% / 1,000** | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 |
| **B. Campuran ID+EN (`B_mixed`)** | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 |
| **C. Konseptual EN (`C_conceptual`)** | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 | 100,0% / 100,0% / 1,000 |
| **D. Ekor Panjang (`D_longtail`)** | 66,7% / 83,3% / 0,750 | 66,7% / 83,3% / **0,778** | 66,7% / 83,3% / 0,746 | 66,7% / **100,0%** / 0,764 | 66,7% / **100,0%** / **0,778** |
| **Total (`N = 24`)** | 83,3% / 91,7% / 0,868 | **91,7% / 95,8% / 0,944** | 91,7% / 95,8% / 0,937 | 91,7% / 100,0% / 0,941 | 91,7% / 100,0% / 0,944 |

**Analisis Win/Loss/Tie (`qwen3_384_raw` vs `minilm_384`)**: **4 menang · 19 seri · 1 kalah**.
- **Kemenangan terbesar pada cross-lingual ID→EN (`A2`, `A4`) & ekor panjang (`D1`, `D3`)**:
  - `A4` (query Indonesia menanyakan aturan urutan timeline yang tersimpan dalam Inggris): `minilm_384` menjatuhkan dokumen target ke **peringkat `#22`** dengan skor kosinus `< 0,15`, sementara `qwen3_384_raw` menempatkannya di **`#1` (`cos_sim = 0,719`)**.
  - `D3` (fakta detail di akhir dokumen `1.927` karakter): `minilm_384` menempatkan target di **peringkat `#26`** akibat penyempitan konteks, sedangkan `qwen3_384_raw` membawanya kembali ke **`#2`** (bahkan mengalahkan `4096d` di `#3`).
  - `A2` naik `#3 → #1` dan `D1` (detail di ekor dokumen `3.305` karakter) naik `#2 → #1`.
- **Satu-satunya kekalahan (`D2`: `#1 → #6` di `384d`, `#4` di `4096d`, `#3` di `4096_instruct`)**: Target adalah satu poin konfigurasi di ujung dokumen arsitektur panjang (`2.179` karakter) yang topik utamanya berbagi tema dengan dokumen saudara berjarak pendek sehingga kepadatan vektor memprioritaskan dokumen ringkas terkait; pada praktik produksi `0x1-ai-memory`, simbol unik seperti nama env var tetap langsung terjaring jalur **FTS5 BM25 dalam RRF hibrid** (`src/db/memories.rs:492-508`), sedangkan kegagalan semantik lintas bahasa (`A4`, `D3`) tidak bisa diselamatkan FTS5.

### B. Dampak Instruksi Qwen3 (`Instruct: ...\nQuery:`)

Kartu model resmi mencatat penurunan `1%–5%` bila query tidak diberi `Instruct:` berbahasa Inggris (`README.md` L58, L205). Hasil empiris di korpus ini menunjukkan nuansa menarik pada dimensi MRL kecil:
- **Sisi positif**: Prefix `Instruct:` **menurunkan noise negatif secara konsisten** (`neg_med` turun dari `0,413` → `0,329` di `384d`, melebarkan margin pemisah `pos_p25 - neg_p95` dari `+0,061` → `+0,094`; dan di `4096d` menaikkan Recall@3 menjadi `100,0%`).
- **Namun di `384d` MRL**: `qwen3_384_raw` (`0,944` MRR) sedikit mengungguli `qwen3_384_instruct` (`0,937`) dan `qwen3_384_canon` (`0,934`) dengan Recall@1 identik (`91,7%`). Artinya, **menjaga [`src/embed.rs`](../../src/embed.rs) tetap sederhana tanpa menambah opsi template `Instruct:` per-model adalah keputusan paling tepat** (Prinsip Ponytail — tanpa kompleksitas skema tambahan untuk selisih negatif di `384d`), dan baru layak dipertimbangkan lagi bila korpus tumbuh ke puluhan ribu baris atau dimensi `sqlite-vec` diperbesar.

### C. Distribusi Skor Kosinus & Kecocokan Threshold `0x1-ai-memory`

`0x1-ai-memory` memiliki dua threshold keras di [`src/db/memories.rs`](../../src/db/memories.rs):
1. **Filter vector KNN (`distance < 0.85` ⇔ `cos_sim > 0,15`)** ([`src/db/memories.rs#L534`](../../src/db/memories.rs#L534)): diverifikasi pada `sqlite-vec-0.1.9/sqlite-vec.c:463-480` memakai `1 - cosine_similarity`.
   - `minilm_384`: median positif `0,353` (p25 `0,301`), median negatif `0,109` (p95 `0,282`) → **`9,8%` pasangan ground-truth gagal lolos filter `distance < 0,85`** (`pass = 90,2%`), termasuk `A4` yang dibuang sebelum penggabungan RRF.
   - `qwen3_384_raw`: median positif **`0,689`** (p25 `0,616`, p75 `0,753`), median negatif `0,413` (p95 `0,555`, maks `0,695`) → **`100,0%` pasangan ground-truth lolos filter `distance < 0,85`**.
2. **Edge Semantik Knowledge Graph (`>= 0,72` proyek sama, `>= 0,80` lintas proyek, maks top-3/node)** ([`src/db/memories.rs#L1870,L1881,L2088`](../../src/db/memories.rs#L1870)):
   - Karena baseline kosinus `Qwen3` bergeser naik (median seluruh `3.486` pasangan korpus: `0,448` vs `0,244` pada `MiniLM`), dikhawatirkan threshold `0,72`/`0,80` memicu ledakan edge palsu.
   - **Hasil inspeksi semua pasangan terpicu**:
     - `minilm_384`: menghasilkan hanya **8 edge** (`8` proyek sama, **`0` lintas proyek** = `0,23%` pasangan).
     - `qwen3_384_raw`: menghasilkan **30 edge** (`20` proyek sama, **`10` lintas proyek** = `0,86%` pasangan) dengan **presisi semantik terverifikasi `30/30` (`100%`)** — semuanya menghubungkan catatan keputusan/PR/arsitektur/insiden yang memang satu topik meski berbeda proyek (misal pasangan lintas-proyek `0,927`, `0,920`, `0,907`, `0,880`, `0,812`). Threshold `0,72`/`0,80` tetap bersih dan tidak perlu dikalibrasi ulang.

---

## 5. Telemetri Latensi & Stabilitas Backfill Langsung

Pengukuran langsung pada daemon aktif (`http://127.0.0.1:10101`, total `874` memori aktif) selama backfill latar belakang berjalan (`10` memori per siklus `30s` di [`src/distill.rs#L390-L414`](../../src/distill.rs#L390-L414)):
- **Progres backfill (`memory_embeddings_meta`)**: `430 / 874` memori (`49,2%`) sudah selesai bermigrasi ke signature model gateway (`api:<model>:384`) dan diisolasi otomatis dari vektor `local_onnx:all-MiniLM-L6-v2:384` yang tersisa (`444` memori) lewat filter `em.model_sig` ([`src/db/memories.rs#L524`](../../src/db/memories.rs#L524)).
- **Reliabilitas `usage_ledger` (`operation = 'embed'`)**: **`431 / 431` panggilan berstatus `ok` (`0` error, tingkat keberhasilan `100,0%`)** dengan rata-rata **`160,8` token input/memori** dan estimasi biaya `$0.00` (endpoint kustom).
- **Knowledge Graph live (`/api/graph?limit=180`)**: Teramati `180` node dan `502` edge (`229` `same_file`, `152` `same_session`, `75` `semantic_similar`, `46` `shared_tag`).

---

## 6. Batasan Arsitektural & Rekomendasi Operasional

1. **Hook prompt memakai API embedding terbatasi `350 ms` + gate relevansi terkalibrasi ([`src/hooks.rs`](../../src/hooks.rs))**:
   - Pada awal evaluasi (`v0.6.2`), hook `UserPromptSubmit`/`PreInvocation` belum memanggil embedding mode `api`. Sejak `v0.6.3`, [`src/hooks.rs#L152-L168`](../../src/hooks.rs#L152-L168) mengaktifkan embedding mode `api` berbatas waktu `350 ms` + LRU `QUERY_CACHE_CAP = 64` (otomatis turun ke FTS5 bila timeout atau `local_only`), dan sejak `v0.6.6` menerapkan `has_meaningful_fts_tokens` serta `filter_prompt_recall_hits` (`<= 0.36` pure / `<= 0.42` hybrid untuk `api:*`; `<= 0.66` / `<= 0.74` untuk `local_onnx:*`) sesuai temuan [audit sistem `v0.6.5`](system-maturity-and-qwen3-audit.md).
2. **Penanganan error & offline**:
   - Timeout `ProviderHttp` default `15s` ([`src/embed.rs#L67`](../../src/embed.rs#L67)); bila gateway remote sementara mati, `embed_text` mencatat `error` di `usage_ledger`, menghentikan batch backfill saat itu (`break` di [`src/distill.rs#L410`](../../src/distill.rs#L410)), dan pencarian otomatis turun halus ke **FTS5 + `LIKE` fallback** tanpa memblokir daemon. Untuk lingkungan offline total (mis. perjalanan tanpa akses internet), pengguna cukup mengganti kembali mode embedding ke `local_onnx` lewat tab **Engine** — seluruh `local_onnx` cache (`~/.0x1-memory/models`) tetap ada dan mekanisme `model_sig` mencegah pencampuran vektor lintas model.
3. **Kredensial terisolasi aman**:
   - `embedding_base_url` dan `embedding_api_key` di [`src/config.rs#L309-L335,L520-L529`](../../src/config.rs#L309-L335) mengisolasi bearer token agar key gateway embedding terpisah penuh dari key LLM OpenRouter, otomatis mengosongkan key lama bila URL embedding berubah, dan menghormati penanda privasi `local_only` proyek kecuali endpoint embedding merupakan loopback HTTP.

---

## Sumber Primer yang Dikutip

- **Model `Qwen3-Embedding-8B`**:
  - HuggingFace Model Card (`README.md`), `config.json`, `1_Pooling/config.json`, `config_sentence_transformers.json`: `https://huggingface.co/Qwen/Qwen3-Embedding-8B`
  - Technical Report (Zhang et al., 2025): `https://arxiv.org/abs/2506.05176` (`v3` HTML: `https://arxiv.org/html/2506.05176v3`)
  - Repositori resmi & skrip evaluasi MRL/MTEB (`evaluation/qwen3_embedding_model.py`, `README.md`): `https://github.com/QwenLM/Qwen3-Embedding`
- **Model Baseline `all-MiniLM-L6-v2` & FastEmbed Runtime**:
  - HuggingFace Model Card, `sentence_bert_config.json`, `1_Pooling/config.json`: `https://huggingface.co/sentence-transformers/all-MiniLM-L6-v2`
  - Varian ONNX terkuantisasi: `https://huggingface.co/Xenova/all-MiniLM-L6-v2`
  - Tabel benchmark resmi SentenceTransformers: `https://raw.githubusercontent.com/huggingface/sentence-transformers/main/docs/_static/html/models_en_sentence_embeddings.html`
  - Crate `fastembed` (`7.8.0`): `src/text_embedding/{mod.rs,init.rs,impl.rs}`, `src/models/text_embedding.rs`
- **vLLM Pooling / Embeddings API**:
  - Dokumentasi & sumber `vllm-project/vllm`: `docs/models/pooling_models/embed.md`, `vllm/pooling_params.py`, `vllm/config/model.py`, `vllm/entrypoints/pooling/embed/protocol.py`, `vllm/model_executor/layers/pooler/seqwise/heads.py`
- **Kode Sumber `0x1-ai-memory`**:
  - [src/config.rs](../../src/config.rs) · [src/embed.rs](../../src/embed.rs) · [src/db/mod.rs](../../src/db/mod.rs) · [src/db/memories.rs](../../src/db/memories.rs) · [src/distill.rs](../../src/distill.rs) · [src/hooks.rs](../../src/hooks.rs) · [src/mcp.rs](../../src/mcp.rs) · [src/server.rs](../../src/server.rs)
