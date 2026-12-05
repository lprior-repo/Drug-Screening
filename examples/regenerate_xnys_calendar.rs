use screener::calendar_source::generate_xnys_sessions;
use std::{env, fs, process::ExitCode};

fn main() -> ExitCode {
    let output_path = env::args()
        .nth(1)
        .unwrap_or_else(|| "data-sources/xnys-sessions.txt".to_owned());
    match regenerate(&output_path) {
        Ok(()) => {
            println!("regenerated pinned XNYS session calendar at {output_path}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("calendar regeneration failed: {message}");
            ExitCode::FAILURE
        }
    }
}

fn regenerate(output_path: &str) -> std::result::Result<(), String> {
    let calendar = generate_xnys_sessions().map_err(|error| error.to_string())?;
    fs::write(output_path, calendar).map_err(|error| format!("cannot write {output_path}: {error}"))
}
