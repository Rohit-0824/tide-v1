#![forbid(unsafe_code)]
use std::{
    env,
    io::{self, BufRead, Write},
    path::Path,
    process::ExitCode,
};
use tide_lab::agents::Committee;
use tide_lab::math::{
    self, DrawdownSummary, MathError, MetricOutcome, UnavailableReason, VarianceKind,
};

fn parse_f64_list(s: &str) -> Result<Vec<f64>, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    trimmed
        .split(',')
        .map(|tok| tok.trim().parse::<f64>().map_err(|_| format!("bad f64: {tok}")))
        .collect()
}

fn parse_i64_list(s: &str) -> Result<Vec<i64>, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    trimmed
        .split(',')
        .map(|tok| tok.trim().parse::<i64>().map_err(|_| format!("bad i64: {tok}")))
        .collect()
}

fn fmt_err(e: &MathError) -> String {
    match e {
        MathError::EmptyInput => "ERR EmptyInput".to_string(),
        MathError::LengthMismatch { left, right } => format!("ERR LengthMismatch:{left}:{right}"),
        MathError::InvalidWindow { window, series_len } => {
            format!("ERR InvalidWindow:{window}:{series_len}")
        }
        MathError::NonFiniteInput { index } => format!("ERR NonFiniteInput:{index}"),
        MathError::NonPositivePriceOrEquity { index } => {
            format!("ERR NonPositivePriceOrEquity:{index}")
        }
        MathError::InvalidCompoundedReturn { index } => {
            format!("ERR InvalidCompoundedReturn:{index}")
        }
        MathError::InvalidParameter { name } => format!("ERR InvalidParameter:{name}"),
        MathError::NumericalOverflow => "ERR NumericalOverflow".to_string(),
    }
}

fn fmt_unavail(r: &UnavailableReason) -> String {
    match r {
        UnavailableReason::Warmup { index, window } => format!("Warmup:{index}:{window}"),
        UnavailableReason::InsufficientObservations { required, actual } => {
            format!("InsufficientObservations:{required}:{actual}")
        }
        UnavailableReason::ZeroVariance { series } => format!("ZeroVariance:{series}"),
        UnavailableReason::MissingTrialDistribution => "MissingTrialDistribution".to_string(),
        UnavailableReason::NonPositiveEdge => "NonPositiveEdge".to_string(),
    }
}

fn fmt_f64(v: f64) -> String {
    format!("{v:.17e}:{:016x}", v.to_bits())
}

fn fmt_outcome_f64(res: Result<MetricOutcome<f64>, MathError>) -> String {
    match res {
        Ok(MetricOutcome::Available(v)) => format!("OK {}", fmt_f64(v)),
        Ok(MetricOutcome::Unavailable(r)) => format!("UNAVAIL {}", fmt_unavail(&r)),
        Err(e) => fmt_err(&e),
    }
}

fn fmt_scalar_f64(res: Result<f64, MathError>) -> String {
    match res {
        Ok(v) => format!("OK {}", fmt_f64(v)),
        Err(e) => fmt_err(&e),
    }
}

fn fmt_outcome_vec(res: Result<MetricOutcome<Vec<f64>>, MathError>) -> String {
    match res {
        Ok(MetricOutcome::Available(vs)) => {
            let joined = vs.iter().map(|v| fmt_f64(*v)).collect::<Vec<_>>().join(",");
            format!("OK_VEC {joined}")
        }
        Ok(MetricOutcome::Unavailable(r)) => format!("UNAVAIL {}", fmt_unavail(&r)),
        Err(e) => fmt_err(&e),
    }
}

fn fmt_outcomes(res: Result<Vec<MetricOutcome<f64>>, MathError>) -> String {
    match res {
        Ok(xs) => {
            let joined = xs
                .iter()
                .map(|o| match o {
                    MetricOutcome::Available(v) => format!("AV:{}", fmt_f64(*v)),
                    MetricOutcome::Unavailable(r) => format!("UN:{}", fmt_unavail(r)),
                })
                .collect::<Vec<_>>()
                .join(";");
            format!("OK_OUTCOMES {joined}")
        }
        Err(e) => fmt_err(&e),
    }
}

fn fmt_dd<A: std::fmt::Display>(res: Result<DrawdownSummary<A>, MathError>) -> String {
    match res {
        Ok(d) => {
            let rrec = d
                .ratio_episode
                .recovery_index
                .map_or_else(|| "NONE".to_string(), |i| i.to_string());
            let arec = d
                .abs_episode
                .recovery_index
                .map_or_else(|| "NONE".to_string(), |i| i.to_string());
            format!(
                "OK_DD {} {} {} {} {} {} {} {} {} {} {} {}",
                fmt_f64(d.max_drawdown_ratio),
                d.ratio_episode.peak_index,
                d.ratio_episode.trough_index,
                rrec,
                d.ratio_episode.underwater_periods,
                d.max_drawdown_abs,
                d.abs_episode.peak_index,
                d.abs_episode.trough_index,
                arec,
                d.abs_episode.underwater_periods,
                d.max_underwater_periods,
                d.recovered_at_end
            )
        }
        Err(e) => fmt_err(&e),
    }
}

fn parse_pair(payload: &str) -> Result<(Vec<f64>, Vec<f64>), String> {
    let (lhs, rhs) = payload
        .split_once('|')
        .ok_or_else(|| "missing '|' separator".to_string())?;
    Ok((parse_f64_list(lhs)?, parse_f64_list(rhs)?))
}

fn parse_window_and_rest(payload: &str) -> Result<(usize, &str), String> {
    let trimmed = payload.trim();
    let (w, rest) = trimmed
        .split_once(' ')
        .map_or((trimmed, ""), |(a, b)| (a, b));
    let win = w.parse::<usize>().map_err(|_| format!("bad window: {w}"))?;
    Ok((win, rest))
}

fn run_math_eval() -> Result<(), String> {
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| format!("stdin error: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (cmd, payload) = trimmed
            .split_once(' ')
            .map_or((trimmed, ""), |(c, p)| (c, p));
        let out = match cmd {
            "ARITH_F64" => fmt_outcome_vec(math::arithmetic_returns(&parse_f64_list(payload)?)),
            "ARITH_PAISE" => {
                fmt_outcome_vec(math::arithmetic_returns_paise(&parse_i64_list(payload)?))
            }
            "LOG_F64" => fmt_outcome_vec(math::log_returns(&parse_f64_list(payload)?)),
            "LOG_PAISE" => fmt_outcome_vec(math::log_returns_paise(&parse_i64_list(payload)?)),
            "COMPOUND" => fmt_scalar_f64(math::compounded_return(&parse_f64_list(payload)?)),
            "CUM_LOG" => fmt_scalar_f64(math::cumulative_log_return(&parse_f64_list(payload)?)),
            "DD_PAISE" => fmt_dd(math::drawdown_summary_paise(&parse_i64_list(payload)?)),
            "DD_F64" => fmt_dd(math::drawdown_summary_f64(&parse_f64_list(payload)?)),
            "DD_RET" => fmt_dd(math::drawdown_from_returns(&parse_f64_list(payload)?)),
            "MEAN" => fmt_scalar_f64(math::mean(&parse_f64_list(payload)?)),
            "VAR_S" => fmt_outcome_f64(math::variance(&parse_f64_list(payload)?, VarianceKind::Sample)),
            "VAR_P" => fmt_outcome_f64(math::variance(&parse_f64_list(payload)?, VarianceKind::Population)),
            "STD_S" => fmt_outcome_f64(math::std_dev(&parse_f64_list(payload)?, VarianceKind::Sample)),
            "STD_P" => fmt_outcome_f64(math::std_dev(&parse_f64_list(payload)?, VarianceKind::Population)),
            "COV_S" => {
                let (xs, ys) = parse_pair(payload)?;
                fmt_outcome_f64(math::covariance(&xs, &ys, VarianceKind::Sample))
            }
            "COV_P" => {
                let (xs, ys) = parse_pair(payload)?;
                fmt_outcome_f64(math::covariance(&xs, &ys, VarianceKind::Population))
            }
            "CORR" => {
                let (xs, ys) = parse_pair(payload)?;
                fmt_outcome_f64(math::pearson_correlation(&xs, &ys))
            }
            "ROLL_VAR_S" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                fmt_outcomes(math::rolling_variance(&parse_f64_list(rest)?, w, VarianceKind::Sample))
            }
            "ROLL_VAR_P" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                fmt_outcomes(math::rolling_variance(
                    &parse_f64_list(rest)?,
                    w,
                    VarianceKind::Population,
                ))
            }
            "ROLL_STD_S" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                fmt_outcomes(math::rolling_std_dev(&parse_f64_list(rest)?, w, VarianceKind::Sample))
            }
            "ROLL_STD_P" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                fmt_outcomes(math::rolling_std_dev(
                    &parse_f64_list(rest)?,
                    w,
                    VarianceKind::Population,
                ))
            }
            "ROLL_COV_S" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                let (xs, ys) = parse_pair(rest)?;
                fmt_outcomes(math::rolling_covariance(&xs, &ys, w, VarianceKind::Sample))
            }
            "ROLL_COV_P" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                let (xs, ys) = parse_pair(rest)?;
                fmt_outcomes(math::rolling_covariance(&xs, &ys, w, VarianceKind::Population))
            }
            "ROLL_CORR" => {
                let (w, rest) = parse_window_and_rest(payload)?;
                let (xs, ys) = parse_pair(rest)?;
                fmt_outcomes(math::rolling_correlation(&xs, &ys, w))
            }
            other => return Err(format!("unknown math-eval command: {other}")),
        };
        writeln!(stdout, "{out}").map_err(|e| format!("stdout error: {e}"))?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.as_slice() == ["--math-eval"] {
        return run_math_eval();
    }
    let [tick, folder] = args.as_slice() else {
        return Err("usage: agents TICK_PAISE HISTORY_FOLDER < later_day.csv | agents --math-eval".into());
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
