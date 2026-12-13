//! Prints the static code map of a source tree as JSON.
//!
//!     ariadne-trace-static <source root> [--scip index.scip]

use std::path::PathBuf;
use std::process::ExitCode;

use ariadne_trace_static::{analyze_dir, ScipIndex};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let mut root = None;
    let mut scip = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--scip" => scip = args.next().map(PathBuf::from),
            "-h" | "--help" => {
                eprintln!("usage: ariadne-trace-static <source root> [--scip index.scip]");
                return ExitCode::SUCCESS;
            }
            _ => root = Some(PathBuf::from(a)),
        }
    }
    let Some(root) = root else {
        eprintln!("usage: ariadne-trace-static <source root> [--scip index.scip]");
        return ExitCode::from(2);
    };
    let index = match scip.map(std::fs::read).transpose() {
        Ok(bytes) => match bytes.map(|b| ScipIndex::from_bytes(&b)).transpose() {
            Ok(i) => i,
            Err(e) => {
                eprintln!("ariadne-trace-static: {e}");
                return ExitCode::FAILURE;
            }
        },
        Err(e) => {
            eprintln!("ariadne-trace-static: reading SCIP index: {e}");
            return ExitCode::FAILURE;
        }
    };
    match analyze_dir(&root, index.as_ref()) {
        Ok(g) => {
            println!("{}", serde_json::to_string_pretty(&g).expect("static graph serialises"));
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("ariadne-trace-static: {e}");
            ExitCode::FAILURE
        }
    }
}
