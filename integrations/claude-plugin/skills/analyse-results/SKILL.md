---
name: analyse-results
description: Explain the results of a finished AARNN experiment in plain English with the numbers behind them, run extra analyses, and point out limits. Use after an experiment completes or when the person asks what an experiment showed.
license: MIT
---

# Analyse results

1. `experiment_status`: make sure it is `completed` (or say what happened).
2. `experiment_summarise`: the server's own summary, computed from the data.
   Start from it; do not contradict it without evidence.
3. `experiment_results`: analyses, per-run statistics (spikes, mean rates,
   wall time), provenance (spec digest, network digest, seed, engine version)
   and, for embodied runs, behaviour metrics. Add `include_data: true` only
   when you need raw spikes or traces; series are capped by `max_values`.
4. `analytics_query`: one more analysis on the same recordings (for example a
   `psth` aligned to a timestamp, or `isi_statistics`). It reuses the data and
   runs nothing new.

## How to report

- Lead with the answer to the person's question, then the numbers: rates in
  Hz, voltages in mV, times in ms, with the spread across runs.
- Compare against the baseline or control the experiment included. If there
  was none, say the result is descriptive.
- Say what the model is: an AARNN network with its depth and template or
  import. Do not present simulation results as measurements from animals.
- Suggest one next experiment when it would settle a doubt.

## Plots

Results are numeric series. In clients that draw charts, plot `scan_curve`
points as a line with markers, rates per neuron set as bars, and PSTHs as
step histograms. Label axes with units.

## Reproducibility

Each run's `digest` and the experiment's spec and network digests identify
it exactly. Rerunning the same spec on the same network gives the same
result digests. Quote them when the person keeps records (logbook skill).
