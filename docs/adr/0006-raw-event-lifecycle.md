# Raw events are never consumed by a failed Distillation

The single `distilled` flag used to mean "no longer offered to Distillation" even when Distillation had been skipped or had failed, so a Raw Event could be silently lost when the provider was unavailable, the budget was exhausted, privacy blocked the call, or the LLM request failed. Raw Events now have an explicit lifecycle — **Processed**, **Deferred**, **Failed**, **Discarded** — and an event becomes **Processed** only after a successful Distillation whose memories were stored; **Deferred** events wait for their blocking condition, while **Failed** events remain visible for a manual retry or discard. Processing is at-least-once: memory writes and the Processed transition commit together, retries are bounded, and a Failed batch blocks later events for the same session until it is retried or discarded. Raw Events still expire under the raw-event retention limit, and events consumed under the old behaviour are not recovered.

## Considered Options

- **Keep the boolean and stop marking events on failure** — simpler, but the existing periodic sweep would retry the LLM on every tick with no limit, no visibility, and no manual control.
- **Retry transient failures forever with backoff** — avoids a Failed state, but keeps spending tokens on a persistent outage and leaves the user no point at which to intervene.
- **A separate distillation queue table** — could model states, but duplicates the raw-event log that already doubles as the Stream event log and its retention policy.

## Consequences

- A **Failed** batch blocks newer batches for its session, so the UI has to show the blocker and offer Retry/Discard; otherwise one bad batch silently stalls a session's memory.
- Because events are processed at-least-once, memory creation must be idempotent and must never be committed separately from the Processed transition.
- **Deferred** events can still be lost if their blocking condition outlasts the retention window; that is a deliberate bound, not a failure of Distillation.
