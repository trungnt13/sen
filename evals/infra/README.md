# Shared evaluation infrastructure

System1 and harness runs use separate tasks and controls. Compare like tasks
and outcomes within one suite. Early failure can look cheap.

## Authentication and selectors

Both runners default to the Codex ChatGPT login at `$CODEX_HOME/auth.json`
(default `~/.codex/auth.json`). Use `--oauth` to select it explicitly. The
temporary copy excludes ID and refresh tokens. The runner does not refresh
or modify your login. The access token must outlast the attempt.

SEN Optimized uses JEV `jev-latest` with `JEV_API_KEY`. To pin the selector,
copy the suite’s profile and set `system1.profiles.jev.model` to a versioned
model. Record the model, config hash and binary hashes. OpenAI Decisions uses
`gpt-6-luna` instead of JEV. With OAuth inference it needs `OPENAI_API_KEY`;
with standard OpenAI API inference it reuses the inference key. Fixed controls
need no selector key.

Only run trusted tasks and binaries. Task code can access temporary credentials.
Do not mount a personal SEN home. System1 sends bounded task and conversation
evidence to the selected provider. Use only data authorized for that provider.
Keep credentials and results private and outside Git.

## Shared behavior metrics

These HTML report diagnostics never add credit to a grade. Missing evidence is
shown as —.

- **Verifier checks** show passed / reported checks (including skips and errors
  in the denominator) from multi-check pytest or RewardKit CTRF reports.
  DeepSWE separates feature (f2p) from regression (p2p) counts. A no-op can
  pass some checks. Do not pool counts across tasks or infer progress from
  binary-only graders.
- **Turns** count CLI turn starts. A **step** is a distinct root response
  with recorded usage, not a tool event. This can include incomplete responses
  and compaction, and misses requests without usage. Cache hit rate weights
  by input tokens. Peak is the maximum reported per-response total tokens
  divided by the model window, not a sum across the turn.
- **Calls** are model-visible function and custom calls. One Code Mode cell
  counts once. Failures include detected tool errors and nonzero command exits,
  which can be intentional. Only calls with returned results enter the rate.
  Activity labels use tool names, command evidence and simple patterns; opaque
  or asynchronous cells can be misclassified. A step gets one activity; tools
  take precedence over accompanying reasoning or commentary.
- **Flags** count affected steps, not calls. A quiet poll needs evidence of
  a still-running operation and no new output. Completion, launch and silence
  alone do not count. Quiet cost covers only all-quiet steps, not the next
  response or the price of waiting. Poll and retry loops require adjacent
  steps polling the same quiet operation or repeating the same failed call
  and result. Duplicates compare identical arguments and normalized results.
  Output bloat means at least 16 KiB of text or a truncation marker.
  Flags overlap and are diagnostic, not proof of waste.
