use std::{
    env,
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use screener::{
    error::{Error, Result},
    reference_worksheet::convert_file,
};

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            let message: String = error
                .to_string()
                .chars()
                .filter(|character| !character.is_control())
                .take(800)
                .collect();
            if writeln!(io::stderr().lock(), "error: {message}").is_err() {
                return ExitCode::from(2);
            }
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let source = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| Error::Invalid(usage().into()))?;
    let destination = args
        .next()
        .map(PathBuf::from)
        .ok_or_else(|| Error::Invalid(usage().into()))?;
    if args.next().is_some() {
        return Err(Error::Invalid(usage().into()));
    }
    let snapshot_id = convert_file(&source, &destination)?;
    writeln!(
        io::stdout().lock(),
        "Created ReferenceSet for comparison snapshot {snapshot_id}"
    )?;
    Ok(())
}

fn usage() -> &'static str {
    "usage: reference-worksheet-import SOURCE.csv DESTINATION.json"
}
