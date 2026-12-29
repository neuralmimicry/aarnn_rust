---
name: credits-and-quota
description: Explain what an AARNN experiment will cost and what the account has used, before and after running. Use when the person asks about cost, credits, quotas, limits, or why a submission was refused as too busy or over quota.
license: MIT
---

# Credits and quota

## Before running

Every estimate gives runs, CPU seconds, GPU seconds, wall time with the
number of runs that execute at once, memory per run, result size and credits.
One credit is one reference CPU-hour; memory, GPU time and real-robot minutes
add to it. Show the estimate's own text and wait for a clear yes.

The estimate is a model fitted to measured runs (its `cost_model_version` and
`calibration_factor` say which; the factor follows this account's own runs).
Actual use can differ; say "about". A submission is never charged more than
the estimate the person confirmed. If the price has risen by more than 10 %
since, or the estimate is over an hour old, the server answers
`estimate_changed`: estimate again, show the new price and ask again.

## After running

`usage_get` shows the account's completed runs, CPU time by node class and
estimated credits. `experiment_results` has each run's wall time.

## Limits you may hit

- **Too busy:** the account already has its maximum active experiments or
  queued runs. Wait for one to finish or cancel one; do not resubmit in a loop.
- **Quota exceeded:** a run went over its CPU or wall-time allowance (a
  multiple of its estimate) and was stopped. Shorten it or split the scan.
- **Too many runs:** the scan is larger than the server allows; reduce axes
  or values.
- **Storage full:** the account's queued and running campaigns already hold
  their share of expanded specs, or an experiment's recordings reached its
  storage budget and it stopped (`failed`, with the runs done so far and
  their analyses). Wait for experiments to finish, or record fewer neurons,
  a coarser sampling interval or fewer runs.

## Payments

These tools never take payments, change plans or touch billing. If the person
asks to buy credits or change a plan, point them to their account page on
`https://neuralmimicry.ai`.
