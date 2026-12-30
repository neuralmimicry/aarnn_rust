// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! A chemistry worker. `chem-worker [--listen ADDR]` (default 127.0.0.1:0)
//! prints `listening <addr>` once it accepts connections.

use std::io::Write;

#[tokio::main]
async fn main() {
    let mut listen = "127.0.0.1:0".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--listen" => listen = args.next().unwrap_or(listen),
            "-h" | "--help" => {
                println!("usage: chem-worker [--listen ADDR]");
                return;
            }
            x => {
                eprintln!("chem-worker: unknown argument {x}");
                std::process::exit(2);
            }
        }
    }
    let l = match tokio::net::TcpListener::bind(&listen).await {
        Ok(l) => l,
        Err(e) => {
            eprintln!("chem-worker: bind {listen}: {e}");
            std::process::exit(1);
        }
    };
    println!("listening {}", l.local_addr().expect("local addr"));
    let _ = std::io::stdout().flush();
    if let Err(e) = aarnn_chem_service::worker::serve(l).await {
        eprintln!("chem-worker: {e}");
        std::process::exit(1);
    }
}
