# Memory Review before a distilled memory is stored

Distillation sometimes stored a guess as a fact, or a note that only mattered that day. Every distilled memory now gets a **Memory Review** first: one model call sees the memory next to the session events and answers whether the note is unsure, whether the events contradict it, and whether it will still help in a month. Rejected memories are not stored, and the Stream tail shows the reason.

- **A separate call, not self-grading.** Asked to grade its own output, Distillation rejected 3 of 88 memories and barely helped with the known bad ones. The review also reads up to 6,000 characters per event instead of 900, because cut-off evidence made it reject true notes.
- **It leans towards keeping.** "No proof visible" is never a reason to reject, since some Clients do not record tool output. A contradiction counts only with a quote that appears in the events. Careful wording in a decision or preference is not a guess.
- **A changed value is not a duplicate.** A new memory that looks like a stored one used to be dropped, so "28" hid "30". Now a short call decides between repeat and changed. A changed one is stored, and the **Replacement Check** deals with the old one.
- **A failed review or repeat check stores the memory** and says so in the Stream tail, because losing a real decision is worse than keeping an unchecked note.
- **Limits.** It catches part of the bad notes, not all: a confident wrong claim that nothing in the events refutes still gets through. Memories saved directly by an agent through MCP are not reviewed.
