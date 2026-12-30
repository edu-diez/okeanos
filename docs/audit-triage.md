# Audit triage

Audit findings that were reviewed and deliberately not fixed. Check here before re-reporting a finding. Each entry points to where its rationale already lives instead of restating it. Findings that were fixed are covered by the code, tests and [CHANGELOG.md](../CHANGELOG.md), not listed here.

Locations name the function, since line numbers drift. Match a new finding by its location and claim, not by an audit's numbering.

| Finding | Claim | Location | Reviewed | Verdict | Rationale | Reopen if |
|---|---|---|---|---|---|---|
| Wall-clock cap allows late side effects | `max_elapsed_sec` is checked when an iteration starts, so a model call or approval wait that crosses it can still be followed by a write or process launch. | `src/harness/react/mod.rs`, `ReactLoop::prepare_iteration` | 2026-12-30 | FALSE_POSITIVE | `max_elapsed_sec` is specified as a per-turn loop-termination limit, not a hard deadline on side effects: [product-spec.md](design/product-spec.md) FR-20 and the `Config` entry under "Public vs private state" in [architecture.md](architecture.md). Overshoot is at most one model call plus one already-approved tool batch. | `max_elapsed_sec` is specified as a hard deadline on tool execution. |
| History copied on every model call | `call_model` copies the message history (`messages.to_vec()`) although the caller could move it in. | `src/harness/react/model_call.rs`, `ReactLoop::call_model` | 2026-12-30 | WONTFIX | The comment at the `messages.to_vec()` call in `call_model`. | Overflow recovery no longer rebuilds `messages`, or profiling shows the copy matters (very large context windows or many model calls per turn). |
