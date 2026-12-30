//! `static/` holds the UI build and is not in the repository. Creating it empty
//! lets `cargo build` work without npm: the server then serves a built-in page.

use std::fs;
use std::process::ExitCode;

fn main() -> ExitCode {
    println!("cargo::rerun-if-changed=static");
    if let Err(e) = fs::create_dir_all("static") {
        eprintln!("cannot create the static directory of the UI: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
