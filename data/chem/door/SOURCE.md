# Fruit-fly odour responses derived from DoOR.data

**Licence: [CC BY-SA 4.0](LICENSE).** If you share these tables or something you
derived from them, credit the authors below and use the same licence. The code
that writes and reads these tables is not derived from them and is MIT.

## Source

- DoOR.data 2.0, the data package of the Database of Odorant Responses, by
  Daniel Münch, C. Giovanni Galizia, Shouwen Ma, Martin Strauch and Anja
  Nissler.
- Please cite: Münch D. and Galizia C. G. (2016) DoOR 2.0 - Comprehensive
  Mapping of *Drosophila melanogaster* Odorant Responses. *Scientific Reports*
  6:21841, [doi:10.1038/srep21841](https://doi.org/10.1038/srep21841). The
  studies that measured each dataset are listed in `door_datasets.csv`.
- <https://github.com/ropensci/DoOR.data>, commit
  `db323a496577c4b4a72b5c2fcd1859e07521ffb5` (package version 2.0.1.9001),
  retrieved 2026-12-30.
- Only the CSV files in `data/` were read. DoOR.functions (GPL-3) was not used,
  and no R code was run or copied.

## Files and changes

Written by `crates/aarnn-chem/src/bin/chem-door-import.rs`:

```text
cargo run --release -p aarnn-chem --bin chem-door-import -- \
    --door-data <DoOR.data>/data --out data/chem/door
```

| File | Content | Changes made |
|---|---|---|
| `door_orn_values.csv` | One row per receptor, odour and dataset (11,335 values) | Reshaped from one table per receptor. Empty (NA) cells dropped. Values unchanged, in the units each dataset reports. The last three columns are added: the value the fit below predicts, the residual, and whether the residual is more than twice the fit's RMS residual. |
| `door_orn_fit.csv` | One row per receptor and spike dataset (223 fits) | New: least-squares fit `value = intercept + slope x consensus` over the odours both have, at least 3 |
| `door_consensus.csv` | DoOR's consensus response matrix (0 to 1) | Reshaped to long rows, NA cells dropped |
| `door_datasets.csv` | Technique, concentration, spontaneous-rate handling, solvent, DOI and response range of each dataset | Two upstream tables joined, columns selected |
| `door_receptors.csv` | Sensillum, neuron, glomerulus and co-receptor of each receptor | The receptors of `ORs.csv` only, columns selected |

## What the numbers are

- They are responses at the *dilution in solvent* each study used, not at a
  concentration in air. `crates/aarnn-chem/src/door.rs` turns them into
  dose-responses with assumptions of ours, each labelled SPECULATIVE there.
  Those assumptions are not part of DoOR.
- The upstream authors have not reviewed or endorsed these tables.
