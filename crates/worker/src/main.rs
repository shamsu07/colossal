//! The worker's program. Only a node starts it.

use std::process::ExitCode;

fn main() -> ExitCode {
    // There is nobody to tell: a worker has no output but its connection to the node, which sees it
    // end.
    match colossal_worker::serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
