// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! The experiment form and propose-with-diff editing.
//!
//! An assistant never edits a form directly. It reads the form
//! ([`FormStore::get`]), proposes changes as RFC 6902 JSON Patch operations
//! ([`FormStore::propose`]) and the person sees the structural diff and the
//! validation result before accepting ([`FormStore::accept`], a human
//! action in the UI, not a model tool). Nothing runs from a form: a run
//! still needs an estimate and an explicit confirmation.

use crate::campaign::json_len_capped;
use crate::validate::{ValidationPolicy, ValidationReport, validate_value};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::Mutex;

/// Most operations in one proposal.
pub const MAX_PATCH_OPS: usize = 128;
/// Largest form document (bytes of JSON).
pub const MAX_FORM_BYTES: usize = 256 * 1024;
/// Most forms kept per tenant (oldest dropped).
pub const MAX_FORMS_PER_TENANT: usize = 32;

/// One RFC 6902 operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
pub enum PatchOp {
    Add { path: String, value: Value },
    Remove { path: String },
    Replace { path: String, value: Value },
    Move { from: String, path: String },
    Copy { from: String, path: String },
    Test { path: String, value: Value },
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize, JsonSchema)]
pub enum PatchError {
    #[error("operation {index}: `{pointer}` is not a valid JSON pointer")]
    InvalidPointer { index: usize, pointer: String },
    #[error("operation {index}: nothing at `{pointer}`")]
    NotFound { index: usize, pointer: String },
    #[error("operation {index}: test failed at `{pointer}`")]
    TestFailed { index: usize, pointer: String },
    #[error("operation {index}: cannot move `{from}` into itself")]
    MoveIntoSelf { index: usize, from: String },
    #[error("too many operations ({count}; at most {max})")]
    TooManyOps { count: usize, max: usize },
    #[error("the document would exceed {max} bytes")]
    TooLarge { max: usize },
}

fn parse_pointer(pointer: &str) -> Option<Vec<String>> {
    if pointer.is_empty() {
        return Some(Vec::new());
    }
    let rest = pointer.strip_prefix('/')?;
    Some(
        rest.split('/')
            .map(|s| s.replace("~1", "/").replace("~0", "~"))
            .collect(),
    )
}

fn array_index(token: &str, len: usize, allow_end: bool) -> Option<usize> {
    if token == "-" {
        return allow_end.then_some(len);
    }
    if token.len() > 1 && token.starts_with('0') {
        return None;
    }
    let index: usize = token.parse().ok()?;
    let limit = if allow_end {
        len
    } else {
        len.saturating_sub(1)
    };
    (index <= limit && (allow_end || len > 0)).then_some(index)
}

fn parent_mut<'a>(doc: &'a mut Value, tokens: &[String]) -> Option<&'a mut Value> {
    let mut current = doc;
    for token in tokens {
        current = match current {
            Value::Object(map) => map.get_mut(token)?,
            Value::Array(items) => {
                let len = items.len();
                items.get_mut(array_index(token, len, false)?)?
            }
            _ => return None,
        };
    }
    Some(current)
}

fn get<'a>(doc: &'a Value, tokens: &[String]) -> Option<&'a Value> {
    let mut current = doc;
    for token in tokens {
        current = match current {
            Value::Object(map) => map.get(token)?,
            Value::Array(items) => items.get(array_index(token, items.len(), false)?)?,
            _ => return None,
        };
    }
    Some(current)
}

fn add(doc: &mut Value, tokens: &[String], value: Value) -> Option<()> {
    let Some((last, parents)) = tokens.split_last() else {
        *doc = value;
        return Some(());
    };
    match parent_mut(doc, parents)? {
        Value::Object(map) => {
            map.insert(last.clone(), value);
            Some(())
        }
        Value::Array(items) => {
            let index = array_index(last, items.len(), true)?;
            items.insert(index, value);
            Some(())
        }
        _ => None,
    }
}

fn remove(doc: &mut Value, tokens: &[String]) -> Option<Value> {
    let (last, parents) = tokens.split_last()?;
    match parent_mut(doc, parents)? {
        Value::Object(map) => map.remove(last),
        Value::Array(items) => {
            let index = array_index(last, items.len(), false)?;
            Some(items.remove(index))
        }
        _ => None,
    }
}

/// Applies `ops` atomically: either all apply or the document is
/// unchanged.
///
/// Growth is bounded while applying, not only at the end: every value an
/// operation inserts (`add`, `replace`, `copy`) counts against a budget of
/// twice [`MAX_FORM_BYTES`], so a chain of self-copies cannot double the
/// document 128 times before the final size check.
pub fn apply_patch(doc: &Value, ops: &[PatchOp]) -> Result<Value, PatchError> {
    if ops.len() > MAX_PATCH_OPS {
        return Err(PatchError::TooManyOps {
            count: ops.len(),
            max: MAX_PATCH_OPS,
        });
    }
    let too_large = || PatchError::TooLarge {
        max: MAX_FORM_BYTES,
    };
    let budget = 2 * MAX_FORM_BYTES;
    let mut inserted = 0usize;
    let mut charge = |value: &Value| -> Result<(), PatchError> {
        let left = budget.saturating_sub(inserted);
        let len = json_len_capped(value, left);
        if len > left {
            return Err(too_large());
        }
        inserted += len;
        Ok(())
    };
    if json_len_capped(doc, MAX_FORM_BYTES) > MAX_FORM_BYTES {
        return Err(too_large());
    }
    let mut out = doc.clone();
    for (index, op) in ops.iter().enumerate() {
        let pointer = |p: &str| {
            parse_pointer(p).ok_or_else(|| PatchError::InvalidPointer {
                index,
                pointer: p.to_string(),
            })
        };
        let missing = |p: &str| PatchError::NotFound {
            index,
            pointer: p.to_string(),
        };
        match op {
            PatchOp::Add { path, value } => {
                charge(value)?;
                add(&mut out, &pointer(path)?, value.clone()).ok_or_else(|| missing(path))?;
            }
            PatchOp::Remove { path } => {
                remove(&mut out, &pointer(path)?).ok_or_else(|| missing(path))?;
            }
            PatchOp::Replace { path, value } => {
                charge(value)?;
                let tokens = pointer(path)?;
                if tokens.is_empty() {
                    out = value.clone();
                } else {
                    let slot = parent_mut(&mut out, &tokens).ok_or_else(|| missing(path))?;
                    *slot = value.clone();
                }
            }
            PatchOp::Move { from, path } => {
                if path.starts_with(&format!("{from}/")) {
                    return Err(PatchError::MoveIntoSelf {
                        index,
                        from: from.clone(),
                    });
                }
                let value = remove(&mut out, &pointer(from)?).ok_or_else(|| missing(from))?;
                add(&mut out, &pointer(path)?, value).ok_or_else(|| missing(path))?;
            }
            PatchOp::Copy { from, path } => {
                let source = get(&out, &pointer(from)?).ok_or_else(|| missing(from))?;
                // Size the source before cloning it.
                charge(source)?;
                let value = source.clone();
                add(&mut out, &pointer(path)?, value).ok_or_else(|| missing(path))?;
            }
            PatchOp::Test { path, value } => {
                if get(&out, &pointer(path)?) != Some(value) {
                    return Err(PatchError::TestFailed {
                        index,
                        pointer: path.clone(),
                    });
                }
            }
        }
    }
    if json_len_capped(&out, MAX_FORM_BYTES) > MAX_FORM_BYTES {
        return Err(too_large());
    }
    Ok(out)
}

/// One structural change.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Change {
    pub path: String,
    pub before: Option<Value>,
    pub after: Option<Value>,
}

/// Leaf-level differences between two documents.
pub fn diff(before: &Value, after: &Value) -> Vec<Change> {
    fn walk(path: String, a: Option<&Value>, b: Option<&Value>, out: &mut Vec<Change>) {
        match (a, b) {
            (Some(Value::Object(x)), Some(Value::Object(y))) => {
                let mut keys: Vec<&String> = x.keys().chain(y.keys()).collect();
                keys.sort();
                keys.dedup();
                for key in keys {
                    walk(
                        format!("{path}/{}", crate::scan::escape_pointer(key)),
                        x.get(key),
                        y.get(key),
                        out,
                    );
                }
            }
            (Some(x), Some(y)) if x == y => {}
            (a, b) => out.push(Change {
                path: if path.is_empty() { "/".into() } else { path },
                before: a.cloned(),
                after: b.cloned(),
            }),
        }
    }
    let mut out = Vec::new();
    walk(String::new(), Some(before), Some(after), &mut out);
    out
}

/// A pending proposal.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct Proposal {
    pub id: String,
    pub base_version: u64,
    pub patches: Vec<PatchOp>,
    pub changes: Vec<Change>,
    pub proposed: Value,
    pub report: ValidationReport,
    /// Short reason from the proposer, shown to the person.
    pub rationale: String,
}

/// What a form looks like to a reader.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FormView {
    pub form_id: String,
    pub version: u64,
    pub value: Value,
    pub report: ValidationReport,
    pub pending: Option<Proposal>,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum FormError {
    #[error("no form `{form_id}`")]
    NotFound { form_id: String },
    #[error("the form changed (now version {current}); read it again and re-propose")]
    VersionConflict { current: u64 },
    #[error("no pending proposal `{proposal_id}`")]
    NoProposal { proposal_id: String },
    #[error("{0}")]
    Patch(PatchError),
    #[error("the form would exceed {max} bytes")]
    TooLarge { max: usize },
}

#[derive(Clone, Debug)]
struct FormState {
    value: Value,
    version: u64,
    pending: Option<Proposal>,
    touched: u64,
}

/// Forms per tenant. Small and in memory: forms are drafts, not results.
#[derive(Debug, Default)]
pub struct FormStore {
    forms: Mutex<HashMap<(String, String), FormState>>,
    clock: std::sync::atomic::AtomicU64,
}

fn empty_form() -> Value {
    let mut map = Map::new();
    map.insert(
        "info".into(),
        serde_json::json!({"title": "Untitled experiment"}),
    );
    Value::Object(map)
}

impl FormStore {
    fn tick(&self) -> u64 {
        self.clock
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1
    }

    /// A copy of the state taken under the lock; validation runs on it
    /// after the lock is released.
    fn snapshot(state: &FormState) -> (Value, u64, Option<Proposal>) {
        (state.value.clone(), state.version, state.pending.clone())
    }

    fn view(
        form_id: &str,
        (value, version, pending): (Value, u64, Option<Proposal>),
        policy: &ValidationPolicy,
    ) -> FormView {
        FormView {
            form_id: form_id.to_string(),
            version,
            report: validate_value(&value, policy).1,
            value,
            pending,
        }
    }

    fn with<T>(&self, f: impl FnOnce(&mut HashMap<(String, String), FormState>) -> T) -> T {
        let mut forms = self.forms.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut forms)
    }

    /// Reads a form, creating an empty one on first use.
    pub fn get(&self, tenant: &str, form_id: &str, policy: &ValidationPolicy) -> FormView {
        let snapshot = self.touch(tenant, form_id);
        Self::view(form_id, snapshot, policy)
    }

    /// Creates the form if needed and returns a snapshot of it.
    fn touch(&self, tenant: &str, form_id: &str) -> (Value, u64, Option<Proposal>) {
        let now = self.tick();
        self.with(|forms| {
            if !forms.contains_key(&(tenant.to_string(), form_id.to_string())) {
                let mine: Vec<(String, String, u64)> = forms
                    .iter()
                    .filter(|((t, _), _)| t == tenant)
                    .map(|((t, f), s)| (t.clone(), f.clone(), s.touched))
                    .collect();
                if mine.len() >= MAX_FORMS_PER_TENANT
                    && let Some(oldest) = mine.iter().min_by_key(|(_, _, t)| *t)
                {
                    forms.remove(&(oldest.0.clone(), oldest.1.clone()));
                }
            }
            let state = forms
                .entry((tenant.to_string(), form_id.to_string()))
                .or_insert_with(|| FormState {
                    value: empty_form(),
                    version: 1,
                    pending: None,
                    touched: now,
                });
            state.touched = now;
            Self::snapshot(state)
        })
    }

    /// Replaces a form's content (a person editing it).
    pub fn set(
        &self,
        tenant: &str,
        form_id: &str,
        value: Value,
        policy: &ValidationPolicy,
    ) -> Result<FormView, FormError> {
        if json_len_capped(&value, MAX_FORM_BYTES) > MAX_FORM_BYTES {
            return Err(FormError::TooLarge {
                max: MAX_FORM_BYTES,
            });
        }
        self.touch(tenant, form_id);
        let now = self.tick();
        let snapshot = self.with(|forms| {
            let state = forms
                .get_mut(&(tenant.to_string(), form_id.to_string()))
                .ok_or_else(|| FormError::NotFound {
                    form_id: form_id.to_string(),
                })?;
            state.value = value;
            state.version += 1;
            state.pending = None;
            state.touched = now;
            Ok(Self::snapshot(state))
        })?;
        Ok(Self::view(form_id, snapshot, policy))
    }

    /// Records a proposal against `base_version` without changing the
    /// form. A newer proposal replaces an older pending one.
    pub fn propose(
        &self,
        tenant: &str,
        form_id: &str,
        base_version: u64,
        patches: Vec<PatchOp>,
        rationale: String,
        policy: &ValidationPolicy,
    ) -> Result<Proposal, FormError> {
        let now = self.tick();
        let not_found = || FormError::NotFound {
            form_id: form_id.to_string(),
        };
        // Copy the base out, patch, diff and validate without the lock, then
        // store the proposal only if nobody changed the form meanwhile.
        let base = self.with(|forms| {
            let state = forms
                .get(&(tenant.to_string(), form_id.to_string()))
                .ok_or_else(not_found)?;
            if state.version != base_version {
                return Err(FormError::VersionConflict {
                    current: state.version,
                });
            }
            Ok(state.value.clone())
        })?;
        let proposed = apply_patch(&base, &patches).map_err(FormError::Patch)?;
        let proposal = Proposal {
            id: format!("prop-{now}"),
            base_version,
            changes: diff(&base, &proposed),
            report: validate_value(&proposed, policy).1,
            proposed,
            patches,
            rationale: rationale
                .chars()
                .take(crate::limits::MAX_TEXT_LEN)
                .collect(),
        };
        self.with(|forms| {
            let state = forms
                .get_mut(&(tenant.to_string(), form_id.to_string()))
                .ok_or_else(not_found)?;
            if state.version != base_version {
                return Err(FormError::VersionConflict {
                    current: state.version,
                });
            }
            state.pending = Some(proposal.clone());
            state.touched = now;
            Ok(proposal)
        })
    }

    /// Applies a pending proposal (a person accepting it).
    pub fn accept(
        &self,
        tenant: &str,
        form_id: &str,
        proposal_id: &str,
        policy: &ValidationPolicy,
    ) -> Result<FormView, FormError> {
        let snapshot = self.with(|forms| {
            let state = forms
                .get_mut(&(tenant.to_string(), form_id.to_string()))
                .ok_or_else(|| FormError::NotFound {
                    form_id: form_id.to_string(),
                })?;
            match state.pending.take() {
                Some(p) if p.id == proposal_id && p.base_version == state.version => {
                    state.value = p.proposed;
                    state.version += 1;
                    Ok(Self::snapshot(state))
                }
                Some(p) if p.id == proposal_id => Err(FormError::VersionConflict {
                    current: state.version,
                }),
                other => {
                    state.pending = other;
                    Err(FormError::NoProposal {
                        proposal_id: proposal_id.to_string(),
                    })
                }
            }
        })?;
        Ok(Self::view(form_id, snapshot, policy))
    }

    /// Drops a pending proposal.
    pub fn reject(&self, tenant: &str, form_id: &str, proposal_id: &str) -> Result<(), FormError> {
        self.with(|forms| {
            let state = forms
                .get_mut(&(tenant.to_string(), form_id.to_string()))
                .ok_or_else(|| FormError::NotFound {
                    form_id: form_id.to_string(),
                })?;
            if state.pending.as_ref().is_some_and(|p| p.id == proposal_id) {
                state.pending = None;
                Ok(())
            } else {
                Err(FormError::NoProposal {
                    proposal_id: proposal_id.to_string(),
                })
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ops(value: Value) -> Vec<PatchOp> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn rfc6902_appendix_examples() {
        // A.1 add an object member; A.2 add an array element; A.3 remove;
        // A.5 replace; A.6 move; A.8 test; A.16 add to the end.
        let doc = json!({"foo": ["bar", "baz"], "a": {"b": 1}});
        let out = apply_patch(
            &doc,
            &ops(json!([
                {"op": "add", "path": "/foo/1", "value": "qux"},
                {"op": "add", "path": "/foo/-", "value": "end"},
                {"op": "remove", "path": "/foo/0"},
                {"op": "replace", "path": "/a/b", "value": 2},
                {"op": "move", "from": "/a/b", "path": "/c"},
                {"op": "copy", "from": "/c", "path": "/d"},
                {"op": "test", "path": "/d", "value": 2},
                {"op": "add", "path": "/x~1y", "value": true}
            ])),
        )
        .unwrap();
        assert_eq!(
            out,
            json!({"foo": ["qux", "baz", "end"], "a": {}, "c": 2, "d": 2, "x/y": true})
        );
    }

    #[test]
    fn failures_leave_the_document_unchanged() {
        let doc = json!({"a": 1});
        let bad = ops(json!([
            {"op": "replace", "path": "/a", "value": 2},
            {"op": "test", "path": "/a", "value": 3}
        ]));
        assert!(matches!(
            apply_patch(&doc, &bad),
            Err(PatchError::TestFailed { index: 1, .. })
        ));
        assert!(apply_patch(&doc, &ops(json!([{"op": "remove", "path": "/zzz"}]))).is_err());
        assert!(
            apply_patch(
                &doc,
                &ops(json!([{"op": "add", "path": "/a/b/c", "value": 1}]))
            )
            .is_err()
        );
        assert!(
            serde_json::from_value::<Vec<PatchOp>>(json!([{"op": "exec", "path": "/"}])).is_err()
        );
    }

    #[test]
    fn self_copies_cannot_grow_the_document_past_the_limit() {
        // Review finding 2: `copy` from the root into a child doubles the
        // document each time; 128 of them must fail early, not allocate
        // 2^128 times the document.
        let doc = json!({"info": {"title": "x".repeat(64 * 1024)}});
        let doubling: Vec<PatchOp> = (0..MAX_PATCH_OPS)
            .map(|i| PatchOp::Copy {
                from: String::new(),
                path: format!("/c{i}"),
            })
            .collect();
        let started = std::time::Instant::now();
        assert!(matches!(
            apply_patch(&doc, &doubling),
            Err(PatchError::TooLarge { .. })
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
        // One large add is refused before it is cloned in, too.
        let big = json!("y".repeat(3 * MAX_FORM_BYTES));
        assert!(matches!(
            apply_patch(
                &doc,
                &[PatchOp::Add {
                    path: "/big".into(),
                    value: big
                }]
            ),
            Err(PatchError::TooLarge { .. })
        ));
        // Small patches still work.
        assert!(
            apply_patch(
                &doc,
                &[PatchOp::Copy {
                    from: "/info".into(),
                    path: "/info2".into()
                }]
            )
            .is_ok()
        );
        assert!(json_len_capped(&doc, 10) > 10);
    }

    #[test]
    fn proposals_need_acceptance_and_a_current_version() {
        let store = FormStore::default();
        let policy = ValidationPolicy::default();
        let form = store.get("t1", "f", &policy);
        let proposal = store
            .propose(
                "t1",
                "f",
                form.version,
                ops(json!([{"op": "replace", "path": "/info/title", "value": "IV curve"}])),
                "rename".into(),
                &policy,
            )
            .unwrap();
        assert_eq!(proposal.changes.len(), 1);
        assert_eq!(proposal.changes[0].path, "/info/title");
        // Not applied until accepted.
        assert_eq!(
            store.get("t1", "f", &policy).value["info"]["title"],
            json!("Untitled experiment")
        );
        let accepted = store.accept("t1", "f", &proposal.id, &policy).unwrap();
        assert_eq!(accepted.value["info"]["title"], json!("IV curve"));
        // A stale base version is refused.
        assert!(matches!(
            store.propose("t1", "f", form.version, Vec::new(), String::new(), &policy),
            Err(FormError::VersionConflict { .. })
        ));
        // Tenants do not see each other's forms.
        assert_eq!(
            store.get("t2", "f", &policy).value["info"]["title"],
            json!("Untitled experiment")
        );
    }
}
