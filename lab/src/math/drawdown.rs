//! Absolute and fractional drawdown primitives with independent episode tracking.

use super::{
    canonical_zero, validate_positive_f64, validate_positive_i64, DrawdownEpisode, DrawdownSummary,
    MathError,
};

fn build_episode_i64(eq: &[i64], peak_index: usize, trough_index: usize) -> DrawdownEpisode {
    if trough_index == peak_index {
        return DrawdownEpisode {
            peak_index: 0,
            trough_index: 0,
            recovery_index: Some(0),
            underwater_periods: 0,
        };
    }
    let peak_val = eq[peak_index];
    let recovery_index = ((trough_index + 1)..eq.len()).find(|&j| eq[j] >= peak_val);
    let underwater_periods = match recovery_index {
        Some(r) => r - peak_index,
        None => eq.len() - 1 - peak_index,
    };
    DrawdownEpisode {
        peak_index,
        trough_index,
        recovery_index,
        underwater_periods,
    }
}

fn build_episode_f64(eq: &[f64], peak_index: usize, trough_index: usize) -> DrawdownEpisode {
    if trough_index == peak_index {
        return DrawdownEpisode {
            peak_index: 0,
            trough_index: 0,
            recovery_index: Some(0),
            underwater_periods: 0,
        };
    }
    let peak_val = eq[peak_index];
    let recovery_index = ((trough_index + 1)..eq.len()).find(|&j| eq[j] >= peak_val);
    let underwater_periods = match recovery_index {
        Some(r) => r - peak_index,
        None => eq.len() - 1 - peak_index,
    };
    DrawdownEpisode {
        peak_index,
        trough_index,
        recovery_index,
        underwater_periods,
    }
}

/// Running `(abs_drawdown_paise, frac_drawdown_ratio)` series for strictly positive paise equity.
pub fn drawdown_series_paise(equity_p: &[i64]) -> Result<Vec<(i64, f64)>, MathError> {
    if equity_p.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_i64(equity_p)?;
    let mut peak = equity_p[0];
    let mut out = Vec::with_capacity(equity_p.len());
    for &e in equity_p {
        if e > peak {
            peak = e;
        }
        let diff_i128 = (peak as i128) - (e as i128);
        let diff_i64 = i64::try_from(diff_i128).map_err(|_| MathError::NumericalOverflow)?;
        let ratio = (diff_i128 as f64) / (peak as f64);
        if !ratio.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push((diff_i64, canonical_zero(ratio)));
    }
    Ok(out)
}

/// Drawdown summary for strictly positive integer-paise equity curves.
pub fn drawdown_summary_paise(equity_p: &[i64]) -> Result<DrawdownSummary<i64>, MathError> {
    if equity_p.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_i64(equity_p)?;
    let mut peak = equity_p[0];
    let mut peak_idx = 0usize;

    let mut max_dd_abs: i64 = 0;
    let mut abs_peak_idx = 0usize;
    let mut abs_trough_idx = 0usize;

    let mut max_dd_ratio: f64 = 0.0;
    let mut ratio_peak_idx = 0usize;
    let mut ratio_trough_idx = 0usize;

    let mut cur_underwater = 0usize;
    let mut max_underwater = 0usize;

    for (i, &e) in equity_p.iter().enumerate() {
        if e > peak {
            peak = e;
            peak_idx = i;
            cur_underwater = 0;
        } else if e == peak {
            cur_underwater = 0;
        } else {
            cur_underwater += 1;
            if cur_underwater > max_underwater {
                max_underwater = cur_underwater;
            }
            let diff_i128 = (peak as i128) - (e as i128);
            let diff_i64 = i64::try_from(diff_i128).map_err(|_| MathError::NumericalOverflow)?;
            let ratio = (diff_i128 as f64) / (peak as f64);
            if !ratio.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            if diff_i64 > max_dd_abs {
                max_dd_abs = diff_i64;
                abs_peak_idx = peak_idx;
                abs_trough_idx = i;
            }
            if ratio > max_dd_ratio {
                max_dd_ratio = ratio;
                ratio_peak_idx = peak_idx;
                ratio_trough_idx = i;
            }
        }
    }

    let recovered_at_end = equity_p[equity_p.len() - 1] >= peak;
    Ok(DrawdownSummary {
        max_drawdown_ratio: canonical_zero(max_dd_ratio),
        ratio_episode: build_episode_i64(equity_p, ratio_peak_idx, ratio_trough_idx),
        max_drawdown_abs: max_dd_abs,
        abs_episode: build_episode_i64(equity_p, abs_peak_idx, abs_trough_idx),
        max_underwater_periods: max_underwater,
        recovered_at_end,
    })
}

/// Drawdown summary for strictly positive finite `f64` equity curves.
pub fn drawdown_summary_f64(equity: &[f64]) -> Result<DrawdownSummary<f64>, MathError> {
    if equity.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_f64(equity)?;
    let mut peak = equity[0];
    let mut peak_idx = 0usize;

    let mut max_dd_abs: f64 = 0.0;
    let mut abs_peak_idx = 0usize;
    let mut abs_trough_idx = 0usize;

    let mut max_dd_ratio: f64 = 0.0;
    let mut ratio_peak_idx = 0usize;
    let mut ratio_trough_idx = 0usize;

    let mut cur_underwater = 0usize;
    let mut max_underwater = 0usize;

    for (i, &e) in equity.iter().enumerate() {
        if e > peak {
            peak = e;
            peak_idx = i;
            cur_underwater = 0;
        } else if e == peak {
            cur_underwater = 0;
        } else {
            cur_underwater += 1;
            if cur_underwater > max_underwater {
                max_underwater = cur_underwater;
            }
            let diff = peak - e;
            let ratio = diff / peak;
            if !diff.is_finite() || !ratio.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            if diff > max_dd_abs {
                max_dd_abs = diff;
                abs_peak_idx = peak_idx;
                abs_trough_idx = i;
            }
            if ratio > max_dd_ratio {
                max_dd_ratio = ratio;
                ratio_peak_idx = peak_idx;
                ratio_trough_idx = i;
            }
        }
    }

    let recovered_at_end = equity[equity.len() - 1] >= peak;
    Ok(DrawdownSummary {
        max_drawdown_ratio: canonical_zero(max_dd_ratio),
        ratio_episode: build_episode_f64(equity, ratio_peak_idx, ratio_trough_idx),
        max_drawdown_abs: canonical_zero(max_dd_abs),
        abs_episode: build_episode_f64(equity, abs_peak_idx, abs_trough_idx),
        max_underwater_periods: max_underwater,
        recovered_at_end,
    })
}

/// Drawdown summary from simple returns anchored at explicit initial wealth `1.0`.
///
/// Fails closed with `MathError::NonPositivePriceOrEquity` if compounded wealth reaches `<= 0.0`,
/// while still validating all remaining elements.
pub fn drawdown_from_returns(simple_returns: &[f64]) -> Result<DrawdownSummary<f64>, MathError> {
    if simple_returns.is_empty() {
        return Err(MathError::EmptyInput);
    }
    for (i, &r) in simple_returns.iter().enumerate() {
        if !r.is_finite() {
            return Err(MathError::NonFiniteInput { index: i });
        }
        if r < -1.0 {
            return Err(MathError::InvalidCompoundedReturn { index: i });
        }
    }
    let mut equity = Vec::with_capacity(simple_returns.len() + 1);
    let mut w = 1.0_f64;
    equity.push(w);
    for (i, &r) in simple_returns.iter().enumerate() {
        w *= 1.0 + r;
        if !w.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        if w <= 0.0 {
            return Err(MathError::NonPositivePriceOrEquity { index: i + 1 });
        }
        equity.push(w);
    }
    drawdown_summary_f64(&equity)
}
