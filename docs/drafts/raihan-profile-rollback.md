# Rollback: profil Raihan & aturan stale

Before running `0x1-memory profile apply --apply`, take a backup first (`0x1-memory backup`).

If you need to roll back after `--apply`, follow this order strictly:
1. Export first with the **NEW** binary (`0x1-memory export`) so `stale` status, `stale_at` date, and `stale_reason` are preserved.
2. Never sync or import with the **OLD** binary once `stale` rows exist — the old binary does not know status `stale` and would normalize those rows back to `active`.
3. Restore the pre-apply backup and/or reinstall the old binary.

Profile text lives in docs/drafts/raihan-profile.md; that file is stored verbatim by `profile apply`, so rollback notes are kept here instead.
