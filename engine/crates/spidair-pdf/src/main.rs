//! The `spidair-pdf` binary: serves the PDF requests of the `pdf` extension on stdin and stdout (see `spidair_pdf::serve`).

use std::io::{self, BufReader};
use std::process::ExitCode;

fn main() -> ExitCode {
    let stdin = BufReader::new(io::stdin());
    match spidair_pdf::serve::run(stdin, io::stdout().lock(), spidair_pdf::serve::IDLE) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
