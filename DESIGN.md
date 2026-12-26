# Design Anchor — `0x1-ai-memory` Console UI

- **Product & primary user task:** Local-first cross-agent memory console (`:10101`) embedded inside the `0x1-memory` Rust binary for inspecting live raw event streams, searching/browsing distilled memories & knowledge graphs, managing client connections, and tuning engine/sync settings.
- **Visual surface / stack:** React 19 + Vite 6 + TypeScript + CSS custom properties (`ui/src/styles/tokens.css`) + `d3-force` graph canvas (`MemoryGraphCanvas.tsx`). Dual theme via `color-scheme: light dark` and `localStorage['color-scheme']`.
- **Observed palette & typography (`ui/src/styles/tokens.css`):**
  - **Rim Day (light):** warm drafting paper (`--color-paper-light: oklch(95.5% 0.009 80)`), lifted card (`--color-paper-2-light`), warm ink (`--color-ink-light`), copper accent (`--color-accent-light: oklch(54% 0.19 42)`).
  - **Rim Night (dark):** lifted charcoal obsidian (`--color-paper-dark: oklch(14% 0.008 75)`), raised surface (`--color-paper-2-dark`), warm off-white ink (`--color-ink-dark`), amber accent (`--color-accent-dark: oklch(72% 0.17 45)`).
  - **Typography:** `--font-display` / `--font-body`: `"Switzer", ui-sans-serif, system-ui, sans-serif`; `--font-outlier`: `"Geist Mono", ui-monospace, monospace`.
- **Primary routes & shared primitives (`ui/src/`):**
  - Pages: `StreamPage`, `MemoriesPage`, `ConnectionsPage`, `EnginePage`, `OnboardingPage`.
  - Reuse existing shared primitives before adding new controls: `ModalDialog`, `RimSelect`, `PaginationBar`, `MemoryInspectorDrawer`, `MemoryGraphCanvas`, `BackupSyncPanel`, `ClientHealthStrip`, `Icons`.
- **Non-negotiables:**
  - Preserve 3:1 contrast on `--color-control-border` and crisp surface separation across both Rim Day and Rim Night.
  - Keep `ui/dist/` rebuilt (`cd ui && pnpm build`) before `cargo build` / `cargo test` because `src/server.rs` embeds `ui/dist/`.
  - Check closed and open states (keyboard + focus) whenever modifying `RimSelect`, `PaginationBar`, `ModalDialog`, or `MemoryInspectorDrawer`.
