# Replacement Checks with two model calls and visible Corrections

Distillation could retire one older memory per new one, and only from the 12 newest in the same project, so cancelled decisions stayed active. Every new memory now gets a **Replacement Check** in the background: hybrid search picks up to 10 similar older memories from its project and global scope and up to 16 from other projects, one model call proposes outdated phrases, and a second call verifies each proposal.

- **Two calls, not one.** On real data a single call flagged 6 of 26 still valid memories; with the verifier it was 2 of 26. A verdict counts only when both calls agree and quote both memories word for word.
- **A partial replacement becomes a Correction, not an edit.** The model is still wrong at times, so the original text stays, the warning says "possibly outdated" and names its source, and the Web UI can remove it. A memory becomes **Superseded** only when both calls say nothing useful is left.
- **Other projects only for computer and AI tool settings.** Repo decisions never affect another project. Pinned memories are never changed. A private project is never compared with, or quoted in, another one.
- **`updated_at` stays the same on a Correction**, because a fresh timestamp would rank the outdated memory as recent. Sync therefore merges corrections by their own `corrected_at`.
- **Cost.** Checks use the configured provider and stop at half of a daily cap, leaving the rest for Distillation. A failed check is retried for about 11 hours, then dropped; the new memory is never affected. Memories that existed before the upgrade are not queued.
