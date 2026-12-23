// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! SONATA `node_types.csv` / `edge_types.csv` tables.
//!
//! Columns are separated by one or more spaces; a field with spaces is
//! double-quoted and a literal quote is doubled. The table is kept verbatim
//! (header and every cell as text) so it can be written back unchanged;
//! typed lookups parse cells on demand.

use std::collections::HashMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CsvTable {
    /// Path relative to the circuit's base directory.
    pub rel_path: String,
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

/// Split one line into fields.
pub fn split_line(line: &str) -> Result<Vec<String>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut had_field = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        if in_q {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    cur.push('"');
                    chars.next();
                } else {
                    in_q = false;
                }
            } else {
                cur.push(c);
            }
        } else if c == '"' {
            in_q = true;
            had_field = true;
        } else if c == ' ' || c == '\t' {
            if had_field {
                out.push(std::mem::take(&mut cur));
                had_field = false;
            }
        } else {
            cur.push(c);
            had_field = true;
        }
    }
    if in_q {
        bail!("unterminated quote in {line:?}");
    }
    if had_field {
        out.push(cur);
    }
    Ok(out)
}

impl CsvTable {
    pub fn parse(rel_path: &str, text: &str) -> Result<Self> {
        let mut lines = text
            .lines()
            .map(|l| l.trim_end_matches('\r'))
            .filter(|l| !l.trim().is_empty());
        let Some(h) = lines.next() else {
            bail!("{rel_path}: empty table");
        };
        let header = split_line(h)?;
        let mut rows = Vec::new();
        for l in lines {
            let mut r = split_line(l)?;
            if r.len() > header.len() {
                bail!(
                    "{rel_path}: row has {} fields, header {}",
                    r.len(),
                    header.len()
                );
            }
            r.resize(header.len(), String::new());
            rows.push(r);
        }
        Ok(Self {
            rel_path: rel_path.to_string(),
            header,
            rows,
        })
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| h == name)
    }

    /// Row index by the value of an id column (`node_type_id`/`edge_type_id`).
    pub fn index_by(&self, id_column: &str) -> HashMap<i64, usize> {
        let mut m = HashMap::new();
        if let Some(c) = self.column(id_column) {
            for (i, r) in self.rows.iter().enumerate() {
                if let Ok(v) = r[c].trim().parse::<i64>() {
                    m.insert(v, i);
                }
            }
        }
        m
    }

    /// Serialise back to the SONATA text form.
    pub fn to_text(&self) -> String {
        fn field(s: &str) -> String {
            if s.is_empty() || s.contains([' ', '\t', '"']) {
                format!("\"{}\"", s.replace('"', "\"\""))
            } else {
                s.to_string()
            }
        }
        let mut out = String::new();
        out.push_str(
            &self
                .header
                .iter()
                .map(|h| field(h))
                .collect::<Vec<_>>()
                .join(" "),
        );
        out.push('\n');
        for r in &self.rows {
            out.push_str(&r.iter().map(|c| field(c)).collect::<Vec<_>>().join(" "));
            out.push('\n');
        }
        out
    }
}

/// A CSV cell as a JSON value: integer, float, or string (`NULL`/`NONE`
/// stay strings; the caller decides what they mean).
pub fn cell_value(s: &str) -> serde_json::Value {
    let t = s.trim();
    if let Ok(i) = t.parse::<i64>() {
        return serde_json::json!(i);
    }
    if let Ok(f) = t.parse::<f64>() {
        if f.is_finite() {
            return serde_json::json!(f);
        }
    }
    serde_json::Value::String(t.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_fields_and_round_trip() {
        let text = "node_type_id model_type   dynamics_params \"a b\"\n100 biophysical \"x \"\"y\"\" z\" NULL\n101 virtual \"\" 3\n";
        let t = CsvTable::parse("t.csv", text).unwrap();
        assert_eq!(
            t.header,
            ["node_type_id", "model_type", "dynamics_params", "a b"]
        );
        assert_eq!(t.rows[0][2], "x \"y\" z");
        assert_eq!(t.rows[1][2], "");
        let again = CsvTable::parse("t.csv", &t.to_text()).unwrap();
        assert_eq!(t, again);
        assert_eq!(t.index_by("node_type_id")[&101], 1);
    }
}
