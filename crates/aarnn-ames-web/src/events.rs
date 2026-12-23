// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! Live events pushed to the UI over server-sent events: `circuit` (a new or
//! changed record), `experiment` (a new or changed result file), `job` (a
//! waveform or PCB job changed state), `fleet` (a board heartbeat or a
//! node demand report), `discovery` (the discovery loop queued, ran,
//! ranked or promoted something) and `storage` (a storage pass ran or
//! pruned under pressure).

use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub name: &'static str,
    pub data: Value,
}

impl Event {
    pub fn job(kind: &str, circuit: &str, status: &str, extra: Option<Value>) -> Self {
        let mut data = json!({"kind": kind, "circuit": circuit, "status": status});
        if let Some(Value::Object(map)) = extra {
            for (k, v) in map {
                data[k] = v;
            }
        }
        Self { name: "job", data }
    }

    pub fn circuit(summary: Value) -> Self {
        Self {
            name: "circuit",
            data: summary,
        }
    }

    pub fn experiment(name: &str, kind: &str) -> Self {
        Self {
            name: "experiment",
            data: json!({"name": name, "kind": kind}),
        }
    }

    pub fn fleet(kind: &str, id: &str, host: &str) -> Self {
        Self {
            name: "fleet",
            data: json!({"kind": kind, "id": id, "host": host}),
        }
    }

    pub fn storage(kind: &str, data: Value) -> Self {
        let mut d = json!({"kind": kind});
        if let Value::Object(map) = data {
            for (k, v) in map {
                d[k] = v;
            }
        }
        Self {
            name: "storage",
            data: d,
        }
    }

    pub fn discovery(kind: &str, data: Value) -> Self {
        let mut d = json!({"kind": kind});
        if let Value::Object(map) = data {
            for (k, v) in map {
                d[k] = v;
            }
        }
        Self {
            name: "discovery",
            data: d,
        }
    }
}
