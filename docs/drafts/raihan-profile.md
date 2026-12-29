# Profil Raihan
- Identitas: Raihan HD. Zona waktu Asia/Jakarta. Bahasa Indonesia. Gaya santai dan singkat, jawaban dulu.
- Aturan tetap: tidak push ke main atau deploy tanpa persetujuan Raihan. Kerja kode lewat Orca. Neon jadi tenaga utama. Codex untuk langkah berat, perhatikan limit 5 jam. Claude Code Pro dihemat kuotanya.
- Perangkat: MacBook untuk dev. Raihan-PC (WSL2) untuk backtest dan pekerjaan berat lewat pc-run, harus senyap. VPS ox1-crypto untuk runtime.
- Langganan: Claude Code, Antigravity, Codex. OpenCode tidak dipakai.
- Proyek aktif: hanster, crypto-trading-bot, 0x1-ai-memory.

## Rollback
Before running `0x1-memory profile apply --apply`, take a backup first (`0x1-memory backup`).

If you need to roll back after `--apply`, follow this order strictly:
1. Export first with the **NEW** binary (`0x1-memory export`) so `stale` status, `stale_at` date, and `stale_reason` are preserved.
2. Never sync or import with the **OLD** binary once `stale` rows exist — the old binary does not know status `stale` and would normalize those rows back to `active`.
3. Restore the pre-apply backup and/or reinstall the old binary.
