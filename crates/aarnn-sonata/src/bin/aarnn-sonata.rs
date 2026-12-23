// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.
//! `aarnn-sonata`: SONATA circuits for AARNN (see `aarnn_sonata::cli`).

use clap::Parser;

#[derive(Parser)]
#[command(
    name = "aarnn-sonata",
    about = "SONATA circuits -> AARNN networks, losslessly"
)]
struct Cli {
    #[command(subcommand)]
    cmd: aarnn_sonata::cli::SonataCmd,
}

fn main() -> anyhow::Result<()> {
    aarnn_sonata::cli::run(Cli::parse().cmd)
}
