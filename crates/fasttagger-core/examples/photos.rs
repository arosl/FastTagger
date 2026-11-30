//! Writes generated photos into a new folder, to use the application on (SPEC.md §12.4).
//!
//! ```text
//! cargo run -p fasttagger-core --example photos -- NEW_FOLDER COUNT
//! ```

use fasttagger_core::synth;
use std::path::Path;
use std::process::ExitCode;

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [folder, count] = arguments.as_slice() else {
        eprintln!("usage: photos NEW_FOLDER COUNT");
        return ExitCode::from(2);
    };
    match write(Path::new(folder), count) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("photos: {why}");
            ExitCode::FAILURE
        }
    }
}

/// Every third photo has keywords. The folder is new, so that no file is ever replaced.
fn write(folder: &Path, count: &str) -> Result<(), String> {
    let count: u32 = count
        .parse()
        .map_err(|_| format!("{count} is not a number of photos"))?;
    std::fs::create_dir(folder).map_err(|e| format!("{} cannot be made: {e}", folder.display()))?;
    synth::write_folder(folder, count, 3).map(drop).map_err(|e| e.message)
}
