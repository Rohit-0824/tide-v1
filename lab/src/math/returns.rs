//! Arithmetic, logarithmic, compounded, and cumulative return primitives.

use super::{
    canonical_zero, neumaier_sum, validate_all_finite, validate_positive_f64,
    validate_positive_i64, MathError, MetricOutcome, UnavailableReason,
};

/// Subtraction-first arithmetic returns from strictly positive integer-paise prices.
pub fn arithmetic_returns_paise(prices_p: &[i64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    if prices_p.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_i64(prices_p)?;
    if prices_p.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: prices_p.len(),
            },
        ));
    }
    let mut out = Vec::with_capacity(prices_p.len() - 1);
    for w in prices_p.windows(2) {
        let prev = w[0] as i128;
        let curr = w[1] as i128;
        let r = ((curr - prev) as f64) / (prev as f64);
        if !r.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push(canonical_zero(r));
    }
    Ok(MetricOutcome::Available(out))
}

/// Subtraction-first arithmetic returns from strictly positive finite `f64` prices.
pub fn arithmetic_returns(prices: &[f64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    if prices.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_f64(prices)?;
    if prices.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: prices.len(),
            },
        ));
    }
    let mut out = Vec::with_capacity(prices.len() - 1);
    for w in prices.windows(2) {
        let prev = w[0];
        let curr = w[1];
        let diff = curr - prev;
        let r = if diff.is_finite() {
            diff / prev
        } else {
            (curr / prev) - 1.0
        };
        if !r.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push(canonical_zero(r));
    }
    Ok(MetricOutcome::Available(out))
}

/// Logarithmic returns from strictly positive integer-paise prices.
pub fn log_returns_paise(prices_p: &[i64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    if prices_p.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_i64(prices_p)?;
    if prices_p.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: prices_p.len(),
            },
        ));
    }
    let mut out = Vec::with_capacity(prices_p.len() - 1);
    for w in prices_p.windows(2) {
        let prev = w[0] as i128;
        let curr = w[1] as i128;
        let r = ((curr - prev) as f64) / (prev as f64);
        let lr = if r.is_finite() && r > -0.5 && r < 0.5 {
            r.ln_1p()
        } else {
            (curr as f64).ln() - (prev as f64).ln()
        };
        if !lr.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push(canonical_zero(lr));
    }
    Ok(MetricOutcome::Available(out))
}

/// Logarithmic returns with `ln_1p` for small changes and `ln(P_t) - ln(P_{t-1})` fallback.
pub fn log_returns(prices: &[f64]) -> Result<MetricOutcome<Vec<f64>>, MathError> {
    if prices.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_positive_f64(prices)?;
    if prices.len() < 2 {
        return Ok(MetricOutcome::Unavailable(
            UnavailableReason::InsufficientObservations {
                required: 2,
                actual: prices.len(),
            },
        ));
    }
    let mut out = Vec::with_capacity(prices.len() - 1);
    for w in prices.windows(2) {
        let prev = w[0];
        let curr = w[1];
        let r = (curr - prev) / prev;
        let lr = if r.is_finite() && r > -0.5 && r < 0.5 {
            r.ln_1p()
        } else {
            curr.ln() - prev.ln()
        };
        if !lr.is_finite() {
            return Err(MathError::NumericalOverflow);
        }
        out.push(canonical_zero(lr));
    }
    Ok(MetricOutcome::Available(out))
}

/// Compensated log-domain compounded return with absorbing `-1.0` total loss and full validation.
pub fn compounded_return(simple_returns: &[f64]) -> Result<f64, MathError> {
    if simple_returns.is_empty() {
        return Err(MathError::EmptyInput);
    }
    let mut total_loss = false;
    let mut sum = 0.0_f64;
    let mut comp = 0.0_f64;
    for (i, &r) in simple_returns.iter().enumerate() {
        if !r.is_finite() {
            return Err(MathError::NonFiniteInput { index: i });
        }
        if r < -1.0 {
            return Err(MathError::InvalidCompoundedReturn { index: i });
        }
        if r == -1.0 {
            total_loss = true;
            continue;
        }
        if !total_loss {
            let lr = r.ln_1p();
            if !lr.is_finite() {
                return Err(MathError::NumericalOverflow);
            }
            let t = sum + lr;
            if sum.abs() >= lr.abs() {
                comp += (sum - t) + lr;
            } else {
                comp += (lr - t) + sum;
            }
            sum = t;
        }
    }
    if total_loss {
        return Ok(-1.0);
    }
    let out = (sum + comp).exp_m1();
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(canonical_zero(out))
}

/// Neumaier-compensated cumulative logarithmic return.
pub fn cumulative_log_return(log_returns: &[f64]) -> Result<f64, MathError> {
    if log_returns.is_empty() {
        return Err(MathError::EmptyInput);
    }
    validate_all_finite(log_returns)?;
    let out = neumaier_sum(log_returns.iter().copied());
    if !out.is_finite() {
        return Err(MathError::NumericalOverflow);
    }
    Ok(canonical_zero(out))
}
