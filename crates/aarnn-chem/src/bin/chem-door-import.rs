// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Builds the DoOR-derived ORN tables in `data/chem/door/` from a checkout
//! of DoOR.data (https://github.com/ropensci/DoOR.data, CC BY-SA 4.0).
//!
//! This tool is our own code (MIT). It reads only DoOR.data's CSV files; it
//! never uses DoOR.functions (GPL-3). The tables it writes are derived from
//! DoOR.data and are therefore CC BY-SA 4.0 (see data/chem/door/LICENSE).
//!
//! ```text
//! chem-door-import --door-data <DoOR.data>/data --out data/chem/door
//! ```
//!
//! What it does to the data (recorded in data/chem/door/SOURCE.md):
//! - reshapes the per-receptor response tables (one column per dataset) into
//!   long rows (receptor, odour, dataset, value), dropping NA cells;
//! - keeps DoOR's dataset metadata, response ranges and receptor mappings
//!   for the receptors listed in ORs.csv;
//! - takes DoOR's consensus response matrix as long rows;
//! - for each receptor and spike dataset, fits value = a + b * consensus by
//!   least squares over the odours both have (at least 3), and marks a
//!   dataset value whose residual exceeds twice the fit's RMS residual.

use aarnn_chem::csv;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

fn read(dir: &Path, name: &str) -> Result<Vec<Vec<String>>, String> {
    let p = dir.join(name);
    let text = fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
    csv::parse(&text, b';').map_err(|e| format!("{}: {e}", p.display()))
}

/// R writes row names without a header field: prefix one.
fn r_records(rows: &[Vec<String>]) -> Result<Vec<BTreeMap<String, String>>, String> {
    let mut rows = rows.to_vec();
    if let Some(h) = rows.first_mut() {
        h.insert(0, "_row".into());
    }
    csv::records(&rows)
}

fn num(s: &str) -> Option<f64> {
    if s == "NA" || s.is_empty() {
        None
    } else {
        s.parse::<f64>().ok().filter(|v| v.is_finite())
    }
}

/// Shortest representation that parses back to the same f64.
fn fmt(v: f64) -> String {
    let s = format!("{v}");
    if s.parse::<f64>().ok() == Some(v) {
        s
    } else {
        format!("{v:e}")
    }
}

struct Fit {
    n: usize,
    a: f64,
    b: f64,
    rmse: f64,
}

fn fit(points: &[(f64, f64)]) -> Option<Fit> {
    let n = points.len();
    if n < 3 {
        return None;
    }
    let nf = n as f64;
    let mx = points.iter().map(|p| p.0).sum::<f64>() / nf;
    let my = points.iter().map(|p| p.1).sum::<f64>() / nf;
    let sxx: f64 = points.iter().map(|p| (p.0 - mx) * (p.0 - mx)).sum();
    if sxx <= 0.0 {
        return None;
    }
    let sxy: f64 = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum();
    let b = sxy / sxx;
    let a = my - b * mx;
    let ss: f64 = points
        .iter()
        .map(|p| {
            let r = p.1 - (a + b * p.0);
            r * r
        })
        .sum();
    // Two fitted parameters.
    let rmse = (ss / (nf - 2.0).max(1.0)).sqrt();
    Some(Fit { n, a, b, rmse })
}

fn main() {
    if let Err(e) = run() {
        eprintln!("chem-door-import: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut door: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--door-data" => door = args.next().map(PathBuf::from),
            "--out" => out = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                println!("usage: chem-door-import --door-data <DoOR.data>/data --out <dir>");
                return Ok(());
            }
            x => return Err(format!("unknown argument {x}")),
        }
    }
    let door = door.ok_or("--door-data is required")?;
    let out = out.ok_or("--out is required")?;
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;

    // Receptors, in ORs.csv order.
    let ors = r_records(&read(&door, "ORs.csv")?)?;
    let receptors: Vec<String> = ors.iter().map(|r| r["OR"].clone()).collect();

    // Mappings.
    let maps = r_records(&read(&door, "door_mappings.csv")?)?;
    let mut rec_lines = vec![csv::line(&[
        "receptor",
        "sensillum",
        "osn",
        "glomerulus",
        "co_receptor",
        "sensillum_type",
        "code",
        "code_osn",
    ])];
    for r in &receptors {
        let m = maps.iter().find(|m| &m["receptor"] == r);
        let g = |k: &str| m.map(|m| m[k].clone()).unwrap_or_default();
        rec_lines.push(csv::line(&[
            r,
            &g("sensillum"),
            &g("OSN"),
            &g("glomerulus"),
            &g("co.receptor"),
            &g("sensillum.type"),
            &g("code"),
            &g("code.OSN"),
        ]));
    }

    // Datasets with their response ranges.
    let info = r_records(&read(&door, "door_dataset_info.csv")?)?;
    let ranges = r_records(&read(&door, "door_response_range.csv")?)?;
    let range_of = |d: &str| ranges.iter().find(|r| r["study"] == d);
    let mut ds_lines = vec![csv::line(&[
        "dataset",
        "study",
        "data_type",
        "technique",
        "concentration",
        "sfr_reported",
        "sfr_subtracted",
        "solvents",
        "doi",
        "range_min",
        "range_max",
        "range_n_odors",
    ])];
    let mut data_type: BTreeMap<String, String> = BTreeMap::new();
    for d in &info {
        let name = &d["dataset"];
        data_type.insert(name.clone(), d["data.type"].clone());
        let rg = range_of(name);
        let rv = |k: &str| rg.map(|r| r[k].clone()).unwrap_or_default();
        ds_lines.push(csv::line(&[
            name,
            &d["study"],
            &d["data.type"],
            &d["technique"],
            &d["concentration"],
            &d["SFR.reported"],
            &d["SFR.substracted"],
            &d["solvents"].replace("<br>", "; "),
            &d["DOI"],
            &rv("min"),
            &rv("max"),
            &rv("n_odors"),
        ]));
    }

    // Consensus matrix (rows: InChIKey or SFR; columns: receptors).
    let cons_rows = read(&door, "door_response_matrix.csv")?;
    let cons = r_records(&cons_rows)?;
    let mut consensus: BTreeMap<(String, String), f64> = BTreeMap::new();
    let mut cons_lines = vec![csv::line(&["receptor", "inchikey", "consensus"])];
    for r in &receptors {
        for row in &cons {
            if let Some(v) = row.get(r).and_then(|s| num(s)) {
                consensus.insert((r.clone(), row["_row"].clone()), v);
                cons_lines.push(csv::line(&[r, &row["_row"], &fmt(v)]));
            }
        }
    }

    // Per-receptor responses.
    let mut val_lines = vec![csv::line(&[
        "receptor",
        "inchikey",
        "cas",
        "odor_name",
        "dataset",
        "value",
        "fit_value",
        "fit_residual",
        "disagrees_with_consensus",
    ])];
    let mut fit_lines = vec![csv::line(&[
        "receptor",
        "dataset",
        "n",
        "intercept",
        "slope",
        "rmse",
    ])];
    let mut n_values = 0usize;
    let mut n_flagged = 0usize;
    let mut with_data = 0usize;
    for r in &receptors {
        let rows = read(&door, &format!("{r}.csv"))?;
        let header = rows.first().ok_or("empty receptor table")?.clone();
        let recs = r_records(&rows)?;
        let datasets: Vec<String> = header[5..].to_vec();
        let mut any = false;
        for d in &datasets {
            let is_spikes = data_type.get(d).map(|t| t == "spikes").unwrap_or(false);
            let mut pts = Vec::new();
            for row in &recs {
                if row["InChIKey"] == "SFR" {
                    continue;
                }
                if let (Some(v), Some(c)) = (
                    num(&row[d]),
                    consensus.get(&(r.clone(), row["InChIKey"].clone())),
                ) {
                    pts.push((*c, v));
                }
            }
            let f = if is_spikes { fit(&pts) } else { None };
            if let Some(f) = &f {
                fit_lines.push(csv::line(&[
                    r,
                    d,
                    &f.n.to_string(),
                    &fmt(f.a),
                    &fmt(f.b),
                    &fmt(f.rmse),
                ]));
            }
            for row in &recs {
                let Some(v) = num(&row[d]) else { continue };
                any = true;
                let key = &row["InChIKey"];
                let (name, cas) = if key == "SFR" {
                    ("spontaneous firing rate".to_string(), String::new())
                } else {
                    (row["Name"].clone(), row["CAS"].clone())
                };
                let (fv, res, flag) = match (&f, consensus.get(&(r.clone(), key.clone()))) {
                    (Some(f), Some(c)) if key != "SFR" => {
                        let fv = f.a + f.b * c;
                        let res = v - fv;
                        let flag = res.abs() > 2.0 * f.rmse;
                        if flag {
                            n_flagged += 1;
                        }
                        (fmt(fv), fmt(res), flag.to_string())
                    }
                    _ => (String::new(), String::new(), String::new()),
                };
                val_lines.push(csv::line(&[
                    r,
                    key,
                    &cas,
                    &name,
                    d,
                    &fmt(v),
                    &fv,
                    &res,
                    &flag,
                ]));
                n_values += 1;
            }
        }
        if any {
            with_data += 1;
        }
    }

    let write = |name: &str, lines: &[String]| -> Result<(), String> {
        let mut s = lines.join("\n");
        s.push('\n');
        fs::write(out.join(name), s).map_err(|e| e.to_string())
    };
    write("door_receptors.csv", &rec_lines)?;
    write("door_datasets.csv", &ds_lines)?;
    write("door_consensus.csv", &cons_lines)?;
    write("door_orn_values.csv", &val_lines)?;
    write("door_orn_fit.csv", &fit_lines)?;
    println!(
        "receptors {} (with data {with_data}), values {n_values}, consensus {}, fits {}, flagged {n_flagged}",
        receptors.len(),
        cons_lines.len() - 1,
        fit_lines.len() - 1
    );
    Ok(())
}
