// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A small CSV reader and writer (RFC 4180 quoting, any one-byte delimiter).

/// Parses delimited text into rows of fields. Quoted fields may hold the
/// delimiter, newlines and doubled quotes.
pub fn parse(text: &str, delim: u8) -> Result<Vec<Vec<String>>, String> {
    let b = text.as_bytes();
    let mut rows = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field: Vec<u8> = Vec::new();
    let mut i = 0;
    let mut quoted = false;
    let mut was_quoted = false;
    while i < b.len() {
        let ch = b[i];
        if quoted {
            if ch == b'"' {
                if i + 1 < b.len() && b[i + 1] == b'"' {
                    field.push(b'"');
                    i += 2;
                    continue;
                }
                quoted = false;
                i += 1;
                continue;
            }
            field.push(ch);
            i += 1;
            continue;
        }
        match ch {
            b'"' if field.is_empty() && !was_quoted => {
                quoted = true;
                was_quoted = true;
            }
            b'\r' => {}
            b'\n' => {
                row.push(take(&mut field)?);
                rows.push(std::mem::take(&mut row));
                was_quoted = false;
            }
            c if c == delim => {
                row.push(take(&mut field)?);
                was_quoted = false;
            }
            c => field.push(c),
        }
        i += 1;
    }
    if quoted {
        return Err("unterminated quoted field".into());
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(take(&mut field)?);
        rows.push(row);
    }
    Ok(rows)
}

fn take(f: &mut Vec<u8>) -> Result<String, String> {
    String::from_utf8(std::mem::take(f)).map_err(|e| e.to_string())
}

/// Quotes a field for comma-separated output when it needs it.
pub fn quote(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Joins fields into one comma-separated line (no newline).
pub fn line(fields: &[&str]) -> String {
    fields
        .iter()
        .map(|f| quote(f))
        .collect::<Vec<_>>()
        .join(",")
}

/// Rows with a header as name -> value maps, for tables whose header is the
/// first row.
pub fn records(
    rows: &[Vec<String>],
) -> Result<Vec<std::collections::BTreeMap<String, String>>, String> {
    let header = rows.first().ok_or("empty table")?;
    let mut out = Vec::new();
    for (n, r) in rows.iter().enumerate().skip(1) {
        if r.len() != header.len() {
            return Err(format!(
                "row {n}: {} fields, header has {}",
                r.len(),
                header.len()
            ));
        }
        out.push(header.iter().cloned().zip(r.iter().cloned()).collect());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoted_fields_and_r_row_names() {
        let t = "\"a\";\"b\"\n\"1\";\"x;y\";2\n\"2\";NA;\"say \"\"hi\"\"\"\n";
        let rows = parse(t, b';').unwrap();
        assert_eq!(rows[0], vec!["a", "b"]);
        assert_eq!(rows[1], vec!["1", "x;y", "2"]);
        assert_eq!(rows[2], vec!["2", "NA", "say \"hi\""]);
        assert_eq!(line(&["2,3-butanedione", "x"]), "\"2,3-butanedione\",x");
    }
}
