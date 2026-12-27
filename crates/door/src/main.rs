//! The door's program. Only a node starts it.

use std::process::ExitCode;

fn main() -> ExitCode {
    // There is nobody to tell: the node sees it end.
    match colossal_door::serve() {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
