#![forbid(unsafe_code)]
use std::{
    env,
    io::{self, BufRead},
    process::ExitCode,
};
use tide_lab::{Lab, Policy, Quote, HEADER};
fn run() -> Result<(), String> {
    let argv: Vec<_> = env::args().skip(1).collect();
    let (mode, tick) = match argv.as_slice() {
        [] => (Policy::Certainty, 1),
        [p, t] if p == "--paper" => (Policy::Paper, t.parse().map_err(|_| "invalid tick")?),
        _ => return Err("usage: tide-lab [--paper TICK_PAISE] < single_session.csv".into()),
    };
    let mut lab = Lab::new(mode, tick)?;
    let mut rows = 0;
    let mut input = io::stdin().lock();
    let mut buf = Vec::new();
    use std::io::Read;
    println!("SIMULATION_ONLY policy={mode:?} tick_p={tick}");
    loop {
        buf.clear();
        if input
            .by_ref()
            .take(257)
            .read_until(b'\n', &mut buf)
            .map_err(|_| "input error")?
            == 0
        {
            break;
        }
        if buf.len() > 256 {
            return Err("line too long".into());
        }
        let line = std::str::from_utf8(&buf)
            .map_err(|_| "invalid UTF8")?
            .trim_end();
        rows += 1;
        if rows == 1 {
            if line != HEADER {
                return Err("invalid CSV header".into());
            }
            continue;
        }
        let msg = Quote::parse(line)
            .and_then(|q| lab.step_outcome(q))
            .map_err(|e| format!("row {rows}: {e}"))?;
        println!("{} {msg}", rows - 1);
    }
    if rows < 2 {
        return Err("no data".into());
    }
    println!("{}", lab.report());
    Ok(())
}
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("INVALID RUN: {e}");
            ExitCode::FAILURE
        }
    }
}
