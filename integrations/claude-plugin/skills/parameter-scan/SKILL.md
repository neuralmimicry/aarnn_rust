---
name: parameter-scan
description: Sweep one or more AARNN experiment parameters (currents, rates, durations, seeds, manipulation strengths, start poses) as a grid or as coupled lists, keep the run count sensible, and plot the result. Use when the person asks how an outcome depends on a parameter or wants to compare several conditions.
license: MIT
---

# Parameter scans

Any numeric field marked as scannable in the schema can be a list instead of a
number. Each list is a scan axis.

- `scan_type: "grid"` (default): every combination. Two axes of 4 and 5
  values give 20 runs.
- `scan_type: "coupled"`: the lists are zipped, so they must have the same
  length. Use it when values belong together (a rate and its matching
  duration).

The validator reports `runs` and the `axes` (JSON pointers with their values).

## Keep it sensible

- Start coarse (4 to 6 values) and refine around the interesting part.
- Seeds are an axis too; three seeds triple the runs.
- The server caps runs per experiment (the validator says when you exceed
  it). Physical-robot experiments allow at most 8 runs.
- The estimate scales with runs: show it before submitting.

## Read it back

`scan_curve` plots a measure against one axis (`axis` is the JSON pointer;
omit it when there is only one). With two axes, ask `analytics_query` for a
`scan_curve` per axis or summarise per run from `experiment_results`. Report
the curve's shape in words: threshold, slope, saturation, optimum.
