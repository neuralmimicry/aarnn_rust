// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT

//! Minimal MJCF reader for the flybody and musculoskeletal models: a tag scanner,
//! default-class inheritance and zero-configuration joint axes in the thorax frame.

use crate::math::*;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub enum Tag {
    Start(String, HashMap<String, String>),
    Empty(String, HashMap<String, String>),
    End(String),
}

/// Scans an XML document into start/empty/end tags (comments and declarations skipped).
pub fn scan(s: &str) -> Vec<Tag> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        if s[i..].starts_with("<!--") {
            i = s[i..].find("-->").map_or(b.len(), |k| i + k + 3);
            continue;
        }
        if s[i..].starts_with("<?") || s[i..].starts_with("<!") {
            i = s[i..].find('>').map_or(b.len(), |k| i + k + 1);
            continue;
        }
        let end = match s[i..].find('>') {
            Some(k) => i + k,
            None => break,
        };
        let inner = &s[i + 1..end];
        i = end + 1;
        if let Some(name) = inner.strip_prefix('/') {
            out.push(Tag::End(name.trim().to_string()));
            continue;
        }
        let (body, empty) = match inner.strip_suffix('/') {
            Some(x) => (x, true),
            None => (inner, false),
        };
        let body = body.trim();
        let name_end = body.find(|c: char| c.is_whitespace()).unwrap_or(body.len());
        let name = body[..name_end].to_string();
        let attrs = parse_attrs(&body[name_end..]);
        out.push(if empty {
            Tag::Empty(name, attrs)
        } else {
            Tag::Start(name, attrs)
        });
    }
    out
}

fn parse_attrs(s: &str) -> HashMap<String, String> {
    let mut m = HashMap::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let ks = i;
        while i < b.len() && b[i] != b'=' && !b[i].is_ascii_whitespace() {
            i += 1;
        }
        let key = s[ks..i].to_string();
        while i < b.len() && (b[i] == b'=' || b[i].is_ascii_whitespace()) {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let q = b[i];
        if q != b'"' && q != b'\'' {
            break;
        }
        i += 1;
        let vs = i;
        while i < b.len() && b[i] != q {
            i += 1;
        }
        m.insert(key, s[vs..i].to_string());
        i += 1;
    }
    m
}

pub fn floats(s: &str) -> Vec<f64> {
    s.split_whitespace()
        .filter_map(|x| x.parse::<f64>().ok())
        .collect()
}

#[derive(Debug, Clone)]
pub struct FbJoint {
    pub name: String,
    /// Joint axis in the thorax (root) frame at qpos = 0.
    pub axis_root: V3,
    pub range: Option<(f64, f64)>,
}

/// Parses a MuJoCo model and returns its hinge joints with root-frame axes at qpos = 0.
pub fn joints(xml: &str) -> Vec<FbJoint> {
    let tags = scan(xml);
    // default classes: name -> (parent, joint attributes)
    let mut defaults: HashMap<String, (Option<String>, HashMap<String, String>)> = HashMap::new();
    let mut dstack: Vec<String> = Vec::new();
    let mut in_default_depth = 0usize;
    for t in &tags {
        match t {
            Tag::Start(n, a) if n == "default" => {
                let cls = a
                    .get("class")
                    .cloned()
                    .unwrap_or_else(|| "main".to_string());
                let parent = dstack.last().cloned();
                defaults
                    .entry(cls.clone())
                    .or_insert((parent, HashMap::new()));
                dstack.push(cls);
                in_default_depth += 1;
            }
            Tag::End(n) if n == "default" => {
                dstack.pop();
                in_default_depth = in_default_depth.saturating_sub(1);
            }
            Tag::Empty(n, a) | Tag::Start(n, a) if n == "joint" && in_default_depth > 0 => {
                if let Some(cls) = dstack.last() {
                    let e = defaults.get_mut(cls).unwrap();
                    for (k, v) in a {
                        e.1.insert(k.clone(), v.clone());
                    }
                }
            }
            _ => {}
        }
    }
    let resolve = |cls: &str, key: &str| -> Option<String> {
        let mut c = Some(cls.to_string());
        while let Some(name) = c {
            let (parent, attrs) = defaults.get(&name)?;
            if let Some(v) = attrs.get(key) {
                return Some(v.clone());
            }
            c = parent.clone();
        }
        None
    };
    // body tree
    let mut out = Vec::new();
    let mut bstack: Vec<(String, M3, Option<String>)> = Vec::new();
    let mut in_world = false;
    for t in &tags {
        match t {
            Tag::Start(n, _) if n == "worldbody" => in_world = true,
            Tag::End(n) if n == "worldbody" => in_world = false,
            Tag::Start(n, a) | Tag::Empty(n, a) if n == "body" && in_world => {
                let parent_r = bstack.last().map_or(ident(), |b| b.1);
                let q = a
                    .get("quat")
                    .map(|s| floats(s))
                    .filter(|v| v.len() == 4)
                    .map_or([1.0, 0.0, 0.0, 0.0], |v| [v[0], v[1], v[2], v[3]]);
                let r = mmul(&parent_r, &quat_m3(q));
                let cc = a
                    .get("childclass")
                    .cloned()
                    .or_else(|| bstack.last().and_then(|b| b.2.clone()));
                let name = a.get("name").cloned().unwrap_or_default();
                if matches!(t, Tag::Start(..)) {
                    bstack.push((name, r, cc));
                }
            }
            Tag::End(n) if n == "body" && in_world => {
                bstack.pop();
            }
            Tag::Empty(n, a) | Tag::Start(n, a) if n == "joint" && in_world => {
                let Some((_, r, cc)) = bstack.last() else {
                    continue;
                };
                let cls = a
                    .get("class")
                    .cloned()
                    .or_else(|| cc.clone())
                    .unwrap_or_else(|| "main".to_string());
                let get = |k: &str| a.get(k).cloned().or_else(|| resolve(&cls, k));
                let ty = get("type").unwrap_or_else(|| "hinge".to_string());
                if ty != "hinge" {
                    continue;
                }
                let axis = get("axis")
                    .map(|s| floats(&s))
                    .filter(|v| v.len() == 3)
                    .map_or([0.0, 0.0, 1.0], |v| [v[0], v[1], v[2]]);
                let range = get("range")
                    .map(|s| floats(&s))
                    .filter(|v| v.len() == 2)
                    .map(|v| (v[0], v[1]));
                out.push(FbJoint {
                    name: a.get("name").cloned().unwrap_or_default(),
                    axis_root: normalize(mvec(r, axis)),
                    range,
                });
            }
            _ => {}
        }
    }
    out
}

/// World rotation of every named body at qpos = 0.
pub fn body_rots(xml: &str) -> HashMap<String, M3> {
    let mut out = HashMap::new();
    let mut stack: Vec<M3> = Vec::new();
    let mut in_world = false;
    for t in scan(xml) {
        match &t {
            Tag::Start(n, _) if n == "worldbody" => in_world = true,
            Tag::End(n) if n == "worldbody" => in_world = false,
            Tag::Start(n, a) | Tag::Empty(n, a) if n == "body" && in_world => {
                let parent = stack.last().copied().unwrap_or_else(ident);
                let q = a
                    .get("quat")
                    .map(|s| floats(s))
                    .filter(|v| v.len() == 4)
                    .map_or([1.0, 0.0, 0.0, 0.0], |v| [v[0], v[1], v[2], v[3]]);
                let r = mmul(&parent, &quat_m3(q));
                if let Some(name) = a.get("name") {
                    out.insert(name.clone(), r);
                }
                if matches!(t, Tag::Start(..)) {
                    stack.push(r);
                }
            }
            Tag::End(n) if n == "body" && in_world => {
                stack.pop();
            }
            _ => {}
        }
    }
    out
}
