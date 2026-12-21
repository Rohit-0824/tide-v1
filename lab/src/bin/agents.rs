#![forbid(unsafe_code)]
use std::{env, io, path::Path, process::ExitCode};
use tide_lab::agents::Committee;
fn run() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [tick, folder] = args.as_slice() else {
        return Err("usage: agents TICK_PAISE HISTORY_FOLDER < later_day.csv".into());
    };
    Committee::train(Path::new(folder), tick.parse().map_err(|_| "invalid tick")?)?
        .evaluate(io::stdin().lock(), |s| println!("{s}"))
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("DISCARD_RUN {e}");
            ExitCode::FAILURE
        }
    }
}
