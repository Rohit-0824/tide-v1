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

fn fmt_bool_vec(res: Result<Vec<bool>, MathError>) -> String {
    match res {
        Ok(vs) => {
            let joined = vs
                .iter()
                .map(|&b| if b { "1" } else { "0" })
                .collect::<Vec<_>>()
                .join(",");
            format!("OK_BOOLS {joined}")
        }
        Err(e) => fmt_err(&e),
    }
}

fn fmt_opt_usize(res: Result<Option<usize>, MathError>) -> String {
    match res {
        Ok(Some(idx)) => format!("OK_OPT_USIZE {idx}"),
        Ok(None) => "OK_OPT_USIZE NONE".to_string(),
        Err(e) => fmt_err(&e),
    }
}

fn parse_intervals(s: &str) -> Result<Vec<tide_lab::math::purged_cv::ObservationInterval>, String> {
    if s.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut previous_start = None;
    for (idx, part) in s.split('|').enumerate() {
        let f: Vec<&str> = part.split(',').collect();
        if f.len() != 3 {
            return Err(format!("PURGED_CV interval {idx} expects start,end,label_ms"));
        }
        let start = f[0].trim().parse::<i64>().map_err(|_| "bad start_ms")?;
        let end = f[1].trim().parse::<i64>().map_err(|_| "bad end_ms")?;
        let label = f[2].trim().parse::<i64>().map_err(|_| "bad label_available_ms")?;
        if start > end {
            return Err(format!("interval {idx} start_ms exceeds end_ms"));
        }
        if label < start {
            return Err(format!("interval {idx} label_available_ms precedes start_ms"));
        }
        if previous_start.is_some_and(|previous| start <= previous) {
            return Err(format!("interval {idx} start_ms is not strictly increasing"));
        }
        previous_start = Some(start);
        out.push(tide_lab::math::purged_cv::ObservationInterval::new(
            idx,
            start,
            end,
            label,
        ));
    }
    Ok(out)
}

fn partition_command_fields<'a, const N: usize>(
    mut payload: &'a str,
    usage: &str,
) -> Result<([&'a str; N], &'a str), String> {
    let mut fields = [""; N];
    for field in &mut fields {
        let (token, rest) = payload
            .trim_start()
            .split_once(char::is_whitespace)
            .ok_or_else(|| usage.to_owned())?;
        *field = token;
        payload = rest;
    }
    let intervals = payload.trim();
    if intervals.is_empty() {
        return Err(usage.to_owned());
    }
    Ok((fields, intervals))
}

fn format_folds(folds: &[tide_lab::math::purged_cv::PartitionFold]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(folds.len());
    for f in folds {
        let join = |xs: &[usize]| xs.iter().map(usize::to_string).collect::<Vec<_>>().join(",");
        parts.push(format!(
            "{}:{}:{}:{}:{}",
            f.fold_index,
            join(&f.train_indices),
            join(&f.test_indices),
            join(&f.purged_indices),
            join(&f.embargoed_indices)
        ));
    }
    format!(
        "OK_FOLDS {}{}",
        parts.len(),
        if parts.is_empty() {
            String::new()
        } else {
            format!(" {}", parts.join(" "))
        }
    )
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
            .split_once(char::is_whitespace)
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
            "SHARPE" => {
                let parts: Vec<&str> = payload.split_whitespace().collect();
                if parts.len() != 4 {
                    return Err("SHARPE expects: S|P rf ann|NONE csv".to_string());
                }
                let kind = match parts[0] {
                    "S" => VarianceKind::Sample,
                    "P" => VarianceKind::Population,
                    other => return Err(format!("bad variance kind: {other}")),
                };
                let rf = parts[1].parse::<f64>().map_err(|_| format!("bad rf: {}", parts[1]))?;
                let ann = if parts[2] == "NONE" {
                    None
                } else {
                    Some(parts[2].parse::<f64>().map_err(|_| format!("bad ann: {}", parts[2]))?)
                };
                let rs = parse_f64_list(parts[3])?;
                fmt_outcome_f64(math::sharpe_ratio(&rs, rf, kind, ann))
            }
            "SKEW" => fmt_outcome_f64(math::skewness(&parse_f64_list(payload)?)),
            "RAW_KURT" => fmt_outcome_f64(math::raw_kurtosis(&parse_f64_list(payload)?)),
            "NORM_CDF" => {
                let x = payload.trim().parse::<f64>().map_err(|_| format!("bad x: {payload}"))?;
                fmt_scalar_f64(math::normal_cdf(x))
            }
            "NORM_PPF" => {
                let p = payload.trim().parse::<f64>().map_err(|_| format!("bad p: {payload}"))?;
                fmt_scalar_f64(math::normal_ppf(p))
            }
            "PSR" => {
                let p: Vec<&str> = payload.split_whitespace().collect();
                if p.len() != 5 {
                    return Err("PSR expects: sr_hat sr_star n_obs skew raw_kurt".to_string());
                }
                let sr_hat = p[0].parse::<f64>().map_err(|_| "bad sr_hat".to_string())?;
                let sr_star = p[1].parse::<f64>().map_err(|_| "bad sr_star".to_string())?;
                let n_obs = p[2].parse::<usize>().map_err(|_| "bad n_obs".to_string())?;
                let skew = p[3].parse::<f64>().map_err(|_| "bad skew".to_string())?;
                let kurt = p[4].parse::<f64>().map_err(|_| "bad raw_kurt".to_string())?;
                fmt_outcome_f64(math::psr(sr_hat, sr_star, n_obs, skew, kurt))
            }
            "DSR" => {
                let p: Vec<&str> = payload.split_whitespace().collect();
                if p.len() != 6 {
                    return Err("DSR expects: sr_hat var|NONE n_trials n_obs skew raw_kurt".to_string());
                }
                let sr_hat = p[0].parse::<f64>().map_err(|_| "bad sr_hat".to_string())?;
                let var = if p[1] == "NONE" {
                    None
                } else {
                    Some(p[1].parse::<f64>().map_err(|_| "bad var".to_string())?)
                };
                let n_trials = p[2].parse::<usize>().map_err(|_| "bad n_trials".to_string())?;
                let n_obs = p[3].parse::<usize>().map_err(|_| "bad n_obs".to_string())?;
                let skew = p[4].parse::<f64>().map_err(|_| "bad skew".to_string())?;
                let kurt = p[5].parse::<f64>().map_err(|_| "bad raw_kurt".to_string())?;
                fmt_outcome_f64(math::dsr(sr_hat, var, n_trials, n_obs, skew, kurt))
            }
            "MIN_TRL" => {
                let p: Vec<&str> = payload.split_whitespace().collect();
                if p.len() != 5 {
                    return Err("MIN_TRL expects: sr_hat sr_star skew raw_kurt conf".to_string());
                }
                let sr_hat = p[0].parse::<f64>().map_err(|_| "bad sr_hat".to_string())?;
                let sr_star = p[1].parse::<f64>().map_err(|_| "bad sr_star".to_string())?;
                let skew = p[2].parse::<f64>().map_err(|_| "bad skew".to_string())?;
                let kurt = p[3].parse::<f64>().map_err(|_| "bad raw_kurt".to_string())?;
                let conf = p[4].parse::<f64>().map_err(|_| "bad conf".to_string())?;
                fmt_outcome_f64(math::min_trl(sr_hat, sr_star, skew, kurt, conf))
            }
            "MIN_BTL" => {
                let p: Vec<&str> = payload.split_whitespace().collect();
                if p.len() != 2 {
                    return Err("MIN_BTL expects: n_trials target_sr".to_string());
                }
                let n_trials = p[0].parse::<usize>().map_err(|_| "bad n_trials".to_string())?;
                let target_sr = p[1].parse::<f64>().map_err(|_| "bad target_sr".to_string())?;
                fmt_outcome_f64(math::min_btl(n_trials, target_sr))
            }
            "PBO" => {
                let (s_str, rest) = payload
                    .trim_start()
                    .split_once(' ')
                    .ok_or_else(|| "PBO expects: num_partitions row1|row2|...".to_string())?;
                let num_partitions = s_str.trim().parse::<usize>().map_err(|_| "bad S".to_string())?;
                let mut matrix = Vec::new();
                for row_str in rest.split('|') {
                    matrix.push(parse_f64_list(row_str)?);
                }
                match math::pbo(&matrix, num_partitions) {
                    Ok(MetricOutcome::Available(s)) => format!(
                        "OK_PBO {} {} {} {}",
                        fmt_f64(s.pbo),
                        fmt_f64(s.prob_oos_loss),
                        fmt_f64(s.logit_mean),
                        s.num_splits
                    ),
                    Ok(MetricOutcome::Unavailable(r)) => format!("UNAVAIL {}", fmt_unavail(&r)),
                    Err(e) => fmt_err(&e),
                }
            }
            "SORTINO" => {
                let (mar_str, rest) = payload
                    .trim_start()
                    .split_once(' ')
                    .ok_or_else(|| "SORTINO expects: mar csv".to_string())?;
                let mar = mar_str.trim().parse::<f64>().map_err(|_| "bad mar".to_string())?;
                let rs = parse_f64_list(rest)?;
                fmt_outcome_f64(math::sortino_ratio(&rs, mar))
            }
            "NET_PF" => fmt_outcome_f64(math::net_profit_factor(&parse_f64_list(payload)?)),
            "HIST_VAR" => {
                let (conf_str, rest) = payload
                    .trim_start()
                    .split_once(' ')
                    .ok_or_else(|| "HIST_VAR expects: confidence csv".to_string())?;
                let conf = conf_str.trim().parse::<f64>().map_err(|_| "bad confidence".to_string())?;
                let rs = parse_f64_list(rest)?;
                fmt_outcome_f64(math::historical_var(&rs, conf))
            }
            "EXP_SHORTFALL" => {
                let (conf_str, rest) = payload
                    .trim_start()
                    .split_once(' ')
                    .ok_or_else(|| "EXP_SHORTFALL expects: confidence csv".to_string())?;
                let conf = conf_str.trim().parse::<f64>().map_err(|_| "bad confidence".to_string())?;
                let rs = parse_f64_list(rest)?;
                fmt_outcome_f64(math::expected_shortfall(&rs, conf))
            }
            "BH_FDR" => {
                let (alpha_str, rest) = payload
                    .trim_start()
                    .split_once(' ')
                    .ok_or_else(|| "BH_FDR expects: alpha csv".to_string())?;
                let alpha = alpha_str.trim().parse::<f64>().map_err(|_| "bad alpha".to_string())?;
                let ps = parse_f64_list(rest)?;
                fmt_bool_vec(math::benjamini_hochberg_fdr(&ps, alpha))
            }
            "PAGE_HINKLEY" => {
                let parts: Vec<&str> = payload.split_whitespace().collect();
                if parts.len() != 3 {
                    return Err("PAGE_HINKLEY expects: delta threshold csv".to_string());
                }
                let delta = parts[0].parse::<f64>().map_err(|_| "bad delta".to_string())?;
                let threshold = parts[1].parse::<f64>().map_err(|_| "bad threshold".to_string())?;
                let vs = parse_f64_list(parts[2])?;
                fmt_opt_usize(math::page_hinkley_drift(&vs, delta, threshold))
            }
            "PURGED_CV" => {
                let ([n_splits, purge_ms, embargo_ms], intervals) = partition_command_fields(
                    payload,
                    "PURGED_CV expects: n_splits purge_ms embargo_ms intervals",
                )?;
                let n_splits = n_splits.parse::<usize>().map_err(|_| "bad n_splits")?;
                let purge_ms = purge_ms.parse::<i64>().map_err(|_| "bad purge_ms")?;
                let embargo_ms = embargo_ms.parse::<i64>().map_err(|_| "bad embargo_ms")?;
                let ivs = parse_intervals(intervals)?;
                let folds = math::purged_k_fold(&ivs, n_splits, purge_ms, embargo_ms)
                    .map_err(|e| format!("PURGED_CV: {e}"))?;
                format_folds(&folds)
            }
            "CPCV" => {
                let ([n_groups, k_test, purge_ms, embargo_ms, max_combos], intervals) =
                    partition_command_fields(
                        payload,
                        "CPCV expects: n_groups k_test purge_ms embargo_ms max_combos intervals",
                    )?;
                let n_groups = n_groups.parse::<usize>().map_err(|_| "bad n_groups")?;
                let k_test = k_test.parse::<usize>().map_err(|_| "bad k_test_groups")?;
                let purge_ms = purge_ms.parse::<i64>().map_err(|_| "bad purge_ms")?;
                let embargo_ms = embargo_ms.parse::<i64>().map_err(|_| "bad embargo_ms")?;
                let max_combos = max_combos.parse::<usize>().map_err(|_| "bad max_combinations")?;
                let ivs = parse_intervals(intervals)?;
                let folds = math::iter_cpcv(&ivs, n_groups, k_test, purge_ms, embargo_ms, max_combos)
                    .map_err(|e| format!("CPCV: {e}"))?;
                format_folds(&folds)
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
