---
name: logbook
description: Keep a reproducible lab logbook of AARNN experiments in a Markdown file the person chooses (question, spec digest, estimate, results, conclusion). Use when the person asks to record, log or document experiments, or to look back at earlier ones.
license: MIT
---

# Experiment logbook

The logbook is a Markdown file in the person's own workspace (for example
`aarnn-logbook.md`). Ask where to keep it the first time; do not create files
unprompted.

## One entry per experiment

```markdown
## 2026-12-17 · L5 pyramidal IV curve (exp-1a2b3c)

- Question: input resistance and rectification of a regular-spiking cell
- Network: template single_cell (RS), network digest sha256:…
- Spec digest: sha256:…  ·  runs: 4  ·  estimate: 0.0021 credits
- Result: input resistance about 180 MΩ, no inward rectification below −0.1 nA
- Run digests: sha256:…, sha256:…, …
- Next: repeat on the imported L5 TTPC morphology
```

Take every value from tool results (`experiment_status`, `experiment_results`,
`experiment_summarise`, the estimate). Keep the spec itself in a sibling JSON
file if the person wants exact reruns.

## Rules

- Never write tokens, approval tokens, cookies or personal data into the
  logbook.
- Do not edit earlier entries; add a dated correction instead.
- Mark conclusions as the person's or yours.
