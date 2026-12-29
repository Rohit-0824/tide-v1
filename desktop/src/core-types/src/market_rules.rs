//! Versioned Indian equity-cash market rules, exchange calendars, session
//! state machine, Closing Auction Session (CAS) timelines, corporate-action
//! adjustments, and effective-date fee-schedule selection (V6-12 / V6-35).
//!
//! Pure, deterministic integer arithmetic only; no I/O, no wall-clock reads,
//! no floats, and `#![forbid(unsafe_code)]` at crate root.
//!
//! Primary official regulatory sources cited:
//! - `NSE/CMTR/62174` (2024-05-24) & `NSE/CMTR/67133` / Ref `33/2025`
//!   (2025-03-13, eff. 2025-04-15): tick-size slabs in `crate::rules`.
//! - `SEBI/HO/MRD/TPD-1/P/CIR/2024/92` & `NSE/FA/64232` (eff. 2024-10-01):
//!   equity cash intraday transaction charges mapped onto existing
//!   `FeePolicyVersion::NseCashIntradayEstimate2026V1` without altering
//!   `event-journal` schema variants.
//! - `NSE/CMTR/73362` (2026-03-18, initial go-live 2026-08-03),
//!   `NSE/CMTR/77355` (detailed modalities), and `NSE/CMTR/77754`
//!   (2026-12-03 implementation notice, revised timings eff. 2026-12-07):
//!   Closing Auction Session (CAS) Phase 1 for F&O-eligible cash equities.
//! - Pending `V6-35` fee-schedule note: BSE `20261217-21` (cash group A,
//!   eff. 2027-01-01, INR 300 per INR 1 crore/side) is distinct from
//!   `20261217-22` (derivatives) and must never be cross-applied.

use crate::fees::FeePolicyVersion;
use crate::rules::{is_valid_order_price, EffectiveDate};
use crate::{Money, Price, Qty};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

const IST_OFFSET_MS: i128 = 19_800_000; // UTC+05:30
const MS_PER_DAY: i128 = 86_400_000;
const SECS_PER_DAY: u32 = 86_400;

/// Maximum depth levels allowed for an order book coverage contract.
pub const MAX_DEPTH_LEVELS: usize = 20;

/// First trading date of NSE Phase 1 Closing Auction Session (`NSE/CMTR/73362`).
pub const CAS_INITIAL_EFFECTIVE_DATE: EffectiveDate = EffectiveDate {
    year: 2026,
    month: 8,
    day: 3,
};

/// Effective date of revised NSE CAS timings (`NSE/CMTR/77754` notice / `NSE/CMTR/77355` modalities).
pub const CAS_REVISED_EFFECTIVE_DATE: EffectiveDate = EffectiveDate {
    year: 2026,
    month: 12,
    day: 7,
};

/// Effective date of `SEBI/HO/MRD/TPD-1/P/CIR/2024/92` / `NSE/FA/64232`.
pub const NSE_FEE_2024_EFFECTIVE_DATE: EffectiveDate = EffectiveDate {
    year: 2024,
    month: 10,
    day: 1,
};

/// Seconds elapsed since IST midnight (`0..86_400`).
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct IstTimeSeconds(u32);

impl IstTimeSeconds {
    pub const fn from_hms(hour: u8, minute: u8, second: u8) -> Option<Self> {
        if hour >= 24 || minute >= 60 || second >= 60 {
            return None;
        }
        Some(Self(
            (hour as u32) * 3_600 + (minute as u32) * 60 + (second as u32),
        ))
    }

    pub const fn as_seconds(self) -> u32 {
        self.0
    }
}

/// Converts UTC epoch milliseconds to `(EffectiveDate, IstTimeSeconds)` in
/// IST (`UTC+05:30`) using checked Howard Hinnant civil-from-days math.
pub fn ist_date_time_from_epoch_ms(epoch_ms: u64) -> Option<(EffectiveDate, IstTimeSeconds)> {
    let ist_ms = i128::from(epoch_ms).checked_add(IST_OFFSET_MS)?;
    let days = ist_ms.div_euclid(MS_PER_DAY);
    let ms_in_day = ist_ms.rem_euclid(MS_PER_DAY);
    let secs_in_day = (ms_in_day / 1_000) as u32;
    if secs_in_day >= SECS_PER_DAY {
        return None;
    }

    // Howard Hinnant civil_from_days (exact Gregorian proleptic calendar).
    let z = days.checked_add(719_468)?;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = (yoe as i128) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    if !(1900..=9999).contains(&y) {
        return None;
    }
    let date = EffectiveDate::new(y as u16, m as u8, d as u8)?;
    Some((date, IstTimeSeconds(secs_in_day)))
}

/// Converts a Gregorian `EffectiveDate` to days since `1970-01-01`.
fn days_from_civil(date: EffectiveDate) -> i128 {
    let mut y = i128::from(date.year);
    let m = i128::from(date.month);
    let d = i128::from(date.day);
    if m <= 2 {
        y -= 1;
    }
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Returns `0 = Sunday ..= 6 = Saturday` (`1970-01-01` was Thursday = `4`).
pub fn day_of_week(date: EffectiveDate) -> u8 {
    (days_from_civil(date) + 4).rem_euclid(7) as u8
}

/// Per-date calendar classification. Unknown/uncovered dates fail closed to
/// [`DaySchedule::UnverifiedClosed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DaySchedule {
    RegularOpen,
    ExceptionalOpen {
        label: String,
        open_sec: u32,
        close_sec: u32,
        cas_enabled: bool,
    },
    WeekendClosed,
    HolidayClosed {
        label: String,
    },
    UnverifiedClosed,
}

/// Versioned exchange calendar with explicit coverage bounds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeCalendar {
    version: String,
    valid_from: EffectiveDate,
    valid_until: EffectiveDate,
    holidays: BTreeMap<EffectiveDate, String>,
    exceptional_sessions: BTreeMap<EffectiveDate, (String, u32, u32, bool)>,
}

impl ExchangeCalendar {
    pub fn new(
        version: &str,
        valid_from: EffectiveDate,
        valid_until: EffectiveDate,
    ) -> Result<Self, MarketRuleError> {
        if version.is_empty() || version.len() > 64 {
            return Err(MarketRuleError::InvalidCalendar("version"));
        }
        if valid_from > valid_until {
            return Err(MarketRuleError::InvalidCalendar("coverage_window"));
        }
        Ok(Self {
            version: version.to_owned(),
            valid_from,
            valid_until,
            holidays: BTreeMap::new(),
            exceptional_sessions: BTreeMap::new(),
        })
    }

    pub fn version(&self) -> &str {
        &self.version
    }

    pub fn add_holiday(&mut self, date: EffectiveDate, label: &str) -> Result<(), MarketRuleError> {
        if date < self.valid_from || date > self.valid_until || label.is_empty() {
            return Err(MarketRuleError::InvalidCalendar("holiday"));
        }
        self.holidays.insert(date, label.to_owned());
        Ok(())
    }

    pub fn add_exceptional_session(
        &mut self,
        date: EffectiveDate,
        label: &str,
        open_time: IstTimeSeconds,
        close_time: IstTimeSeconds,
        cas_enabled: bool,
    ) -> Result<(), MarketRuleError> {
        if date < self.valid_from
            || date > self.valid_until
            || label.is_empty()
            || open_time.0 >= close_time.0
        {
            return Err(MarketRuleError::InvalidCalendar("exceptional_session"));
        }
        self.exceptional_sessions
            .insert(date, (label.to_owned(), open_time.0, close_time.0, cas_enabled));
        Ok(())
    }

    pub fn day_schedule(&self, date: EffectiveDate) -> DaySchedule {
        if date < self.valid_from || date > self.valid_until {
            return DaySchedule::UnverifiedClosed;
        }
        if let Some((label, open_sec, close_sec, cas_enabled)) =
            self.exceptional_sessions.get(&date)
        {
            return DaySchedule::ExceptionalOpen {
                label: label.clone(),
                open_sec: *open_sec,
                close_sec: *close_sec,
                cas_enabled: *cas_enabled,
            };
        }
        if let Some(label) = self.holidays.get(&date) {
            return DaySchedule::HolidayClosed {
                label: label.clone(),
            };
        }
        let dow = day_of_week(date);
        if dow == 0 || dow == 6 {
            return DaySchedule::WeekendClosed;
        }
        DaySchedule::RegularOpen
    }
}

/// Whether a cash-equity security is eligible for the Closing Auction Session.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CasEligibility {
    FnoCashEligible,
    NonFnoCash,
}

/// Effective-date version of NSE Closing Auction Session rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CasRuleVersion {
    PreCasVwapOnly,
    /// `NSE/CMTR/73362` initial rollout (`2026-08-03..=2026-12-06`).
    CasPhase1Initial2026Aug03,
    /// `NSE/CMTR/77754` (notice) / `NSE/CMTR/77355` (modalities) revised 15:30–15:40 IST CAS (`>= 2026-12-07`).
    CasRevised2026Dec07,
}

pub fn cas_rule_for_date(date: EffectiveDate) -> CasRuleVersion {
    if date >= CAS_REVISED_EFFECTIVE_DATE {
        CasRuleVersion::CasRevised2026Dec07
    } else if date >= CAS_INITIAL_EFFECTIVE_DATE {
        CasRuleVersion::CasPhase1Initial2026Aug03
    } else {
        CasRuleVersion::PreCasVwapOnly
    }
}

/// Deterministic NSE equity-cash session state.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarketSessionState {
    UnverifiedClosed,
    Closed,
    PreOpenOrderEntry,
    PreOpenRandomClose,
    PreOpenMatching,
    PreOpenBuffer,
    Continuous,
    ClosingAuctionReference,
    ClosingAuctionOrderEntry,
    ClosingAuctionLimitOnly,
    ClosingAuctionMatching,
    PostClose,
}

const fn hms(h: u32, m: u32, s: u32) -> u32 {
    h * 3_600 + m * 60 + s
}

/// Computes the deterministic NSE cash-equity session state for `(date, ist_time)`.
pub fn market_session_state(
    date: EffectiveDate,
    ist_time: IstTimeSeconds,
    calendar: &ExchangeCalendar,
    cas_eligibility: CasEligibility,
) -> MarketSessionState {
    let sec = ist_time.0;
    match calendar.day_schedule(date) {
        DaySchedule::UnverifiedClosed => MarketSessionState::UnverifiedClosed,
        DaySchedule::WeekendClosed | DaySchedule::HolidayClosed { .. } => {
            MarketSessionState::Closed
        }
        DaySchedule::ExceptionalOpen {
            open_sec,
            close_sec,
            cas_enabled,
            ..
        } => {
            if sec >= open_sec && sec < close_sec {
                MarketSessionState::Continuous
            } else if cas_enabled && sec >= close_sec && sec < close_sec.saturating_add(600) {
                MarketSessionState::ClosingAuctionMatching
            } else {
                MarketSessionState::Closed
            }
        }
        DaySchedule::RegularOpen => {
            if sec < hms(9, 0, 0) {
                MarketSessionState::Closed
            } else if sec < hms(9, 7, 0) {
                MarketSessionState::PreOpenOrderEntry
            } else if sec < hms(9, 8, 0) {
                // Random closure minute: fail-closed for deterministic admission.
                MarketSessionState::PreOpenRandomClose
            } else if sec < hms(9, 12, 0) {
                MarketSessionState::PreOpenMatching
            } else if sec < hms(9, 15, 0) {
                MarketSessionState::PreOpenBuffer
            } else if sec < hms(15, 30, 0) {
                MarketSessionState::Continuous
            } else if cas_eligibility == CasEligibility::FnoCashEligible {
                match cas_rule_for_date(date) {
                    CasRuleVersion::CasRevised2026Dec07 => {
                        if sec < hms(15, 31, 0) {
                            MarketSessionState::ClosingAuctionReference
                        } else if sec < hms(15, 36, 0) {
                            MarketSessionState::ClosingAuctionOrderEntry
                        } else if sec < hms(15, 40, 0) {
                            MarketSessionState::ClosingAuctionLimitOnly
                        } else if sec < hms(15, 50, 0) {
                            MarketSessionState::ClosingAuctionMatching
                        } else if sec < hms(16, 0, 0) {
                            MarketSessionState::PostClose
                        } else {
                            MarketSessionState::Closed
                        }
                    }
                    CasRuleVersion::CasPhase1Initial2026Aug03 => {
                        if sec < hms(15, 35, 0) {
                            MarketSessionState::ClosingAuctionReference
                        } else if sec < hms(15, 40, 0) {
                            MarketSessionState::ClosingAuctionOrderEntry
                        } else if sec < hms(15, 45, 0) {
                            MarketSessionState::ClosingAuctionLimitOnly
                        } else if sec < hms(15, 50, 0) {
                            MarketSessionState::ClosingAuctionMatching
                        } else if sec < hms(16, 0, 0) {
                            MarketSessionState::PostClose
                        } else {
                            MarketSessionState::Closed
                        }
                    }
                    CasRuleVersion::PreCasVwapOnly => {
                        if sec >= hms(15, 40, 0) && sec < hms(16, 0, 0) {
                            MarketSessionState::PostClose
                        } else {
                            MarketSessionState::Closed
                        }
                    }
                }
            } else if sec >= hms(15, 40, 0) && sec < hms(16, 0, 0) {
                MarketSessionState::PostClose
            } else {
                MarketSessionState::Closed
            }
        }
    }
}

/// Order price type checked during session admission.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RuleOrderType {
    Limit,
    Market,
}

/// Tick-size source for admission: either an instrument-specific override
/// (matching `market-data::InstrumentMetadata::tick_size`) or the date-versioned
/// NSE slab table in `crate::rules`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TickRuleInput {
    ReferencePrice(Price),
    ExplicitTick(Price),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OrderAdmissionRejection {
    SessionClosed(MarketSessionState),
    MarketOrderDisallowedInLimitOnlyWindow,
    InvalidQuantity,
    InvalidPrice,
    TickMisaligned,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum OrderAdmissionDecision {
    Admitted(MarketSessionState),
    Rejected(OrderAdmissionRejection),
}

/// Deterministic session-aware order admission check.
///
/// Fails closed for **all** orders (including `reduce_only` exits) during
/// closed, unverified, random-close, reference, matching, buffer, and
/// post-close windows. Explicitly checks `qty.0 > 0` and `price.0 > 0`.
#[allow(clippy::too_many_arguments)]
pub fn admit_order_for_session(
    date: EffectiveDate,
    ist_time: IstTimeSeconds,
    calendar: &ExchangeCalendar,
    cas_eligibility: CasEligibility,
    order_type: RuleOrderType,
    order_price: Option<Price>,
    qty: Qty,
    tick_input: TickRuleInput,
    _reduce_only: bool,
) -> OrderAdmissionDecision {
    if qty.0 <= 0 {
        return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidQuantity);
    }
    let state = market_session_state(date, ist_time, calendar, cas_eligibility);
    match state {
        MarketSessionState::PreOpenOrderEntry
        | MarketSessionState::Continuous
        | MarketSessionState::ClosingAuctionOrderEntry => {}
        MarketSessionState::ClosingAuctionLimitOnly => {
            if order_type == RuleOrderType::Market {
                return OrderAdmissionDecision::Rejected(
                    OrderAdmissionRejection::MarketOrderDisallowedInLimitOnlyWindow,
                );
            }
        }
        closed => {
            return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::SessionClosed(
                closed,
            ));
        }
    }
    if order_type == RuleOrderType::Limit {
        let Some(price) = order_price else {
            return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice);
        };
        if price.0 <= 0 {
            return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice);
        }
        let aligned = match tick_input {
            TickRuleInput::ExplicitTick(tick) => tick.0 > 0 && price.is_multiple_of_tick(tick),
            TickRuleInput::ReferencePrice(ref_price) => {
                is_valid_order_price(date, ref_price, price)
            }
        };
        if !aligned {
            return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::TickMisaligned);
        }
    } else if order_price.is_some() {
        return OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice);
    }
    OrderAdmissionDecision::Admitted(state)
}

/// Corporate action with unambiguous numerator/denominator semantics.
///
/// - `Split { new_shares, old_shares }`: `2:1` split multiplies share count by `2/1`.
/// - `Bonus { bonus_shares, per_held_shares }`: `1:1` bonus multiplies share count
///   by `(1 + 1) / 1 = 2/1` (NOT `1/1`).
/// - `CashDividend { paise_per_share }`: ex-date cash credit per held share.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CorporateAction {
    Split {
        ex_date: EffectiveDate,
        new_shares: u64,
        old_shares: u64,
    },
    Bonus {
        ex_date: EffectiveDate,
        bonus_shares: u64,
        per_held_shares: u64,
    },
    CashDividend {
        ex_date: EffectiveDate,
        paise_per_share: i64,
    },
}

/// Exact integer outcome of applying a corporate action to a position lot.
///
/// `total_cost` is conserved verbatim across splits and bonuses; indivisible
/// share fractions are reported explicitly as `fractional_remainder_num / fractional_den`
/// rather than silently truncated away.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AdjustedPosition {
    pub adjusted_qty: Qty,
    pub total_cost: Money,
    pub fractional_remainder_num: u64,
    pub fractional_den: u64,
    pub cash_credit: Money,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum MarketRuleError {
    #[error("invalid exchange calendar field: {0}")]
    InvalidCalendar(&'static str),
    #[error("invalid corporate action ratio or amount")]
    InvalidCorporateAction,
    #[error("arithmetic overflow")]
    Overflow,
    #[error("adjusted historical price is non-positive")]
    NonPositiveAdjustedPrice,
    #[error("invalid quantity")]
    InvalidQuantity,
}

fn action_multiplier(action: CorporateAction) -> Result<Option<(i128, i128)>, MarketRuleError> {
    match action {
        CorporateAction::Split {
            new_shares,
            old_shares,
            ..
        } => {
            if new_shares == 0 || old_shares == 0 {
                return Err(MarketRuleError::InvalidCorporateAction);
            }
            Ok(Some((i128::from(new_shares), i128::from(old_shares))))
        }
        CorporateAction::Bonus {
            bonus_shares,
            per_held_shares,
            ..
        } => {
            if bonus_shares == 0 || per_held_shares == 0 {
                return Err(MarketRuleError::InvalidCorporateAction);
            }
            let num = i128::from(per_held_shares)
                .checked_add(i128::from(bonus_shares))
                .ok_or(MarketRuleError::Overflow)?;
            Ok(Some((num, i128::from(per_held_shares))))
        }
        CorporateAction::CashDividend {
            paise_per_share, ..
        } => {
            if paise_per_share <= 0 {
                return Err(MarketRuleError::InvalidCorporateAction);
            }
            Ok(None)
        }
    }
}

pub fn adjust_position_lot(
    qty: Qty,
    total_cost: Money,
    action: CorporateAction,
) -> Result<AdjustedPosition, MarketRuleError> {
    if qty.0 < 0 {
        return Err(MarketRuleError::InvalidQuantity);
    }
    match action_multiplier(action)? {
        Some((num, den)) => {
            let scaled = i128::from(qty.0)
                .checked_mul(num)
                .ok_or(MarketRuleError::Overflow)?;
            let whole = scaled / den;
            let rem = scaled % den;
            if whole > i128::from(i64::MAX) || rem > i128::from(u64::MAX) || den > i128::from(u64::MAX)
            {
                return Err(MarketRuleError::Overflow);
            }
            Ok(AdjustedPosition {
                adjusted_qty: Qty(whole as i64),
                total_cost,
                fractional_remainder_num: rem as u64,
                fractional_den: den as u64,
                cash_credit: Money::ZERO,
            })
        }
        None => {
            let CorporateAction::CashDividend {
                paise_per_share, ..
            } = action
            else {
                unreachable!()
            };
            let credit = i128::from(qty.0)
                .checked_mul(i128::from(paise_per_share))
                .ok_or(MarketRuleError::Overflow)?;
            if credit > i128::from(i64::MAX) {
                return Err(MarketRuleError::Overflow);
            }
            Ok(AdjustedPosition {
                adjusted_qty: qty,
                total_cost,
                fractional_remainder_num: 0,
                fractional_den: 1,
                cash_credit: Money(credit as i64),
            })
        }
    }
}

pub fn adjust_historical_price(
    price: Price,
    action: CorporateAction,
) -> Result<Price, MarketRuleError> {
    if price.0 <= 0 {
        return Err(MarketRuleError::NonPositiveAdjustedPrice);
    }
    match action_multiplier(action)? {
        Some((num, den)) => {
            let adj = i128::from(price.0)
                .checked_mul(den)
                .ok_or(MarketRuleError::Overflow)?
                / num;
            if adj <= 0 {
                return Err(MarketRuleError::NonPositiveAdjustedPrice);
            }
            if adj > i128::from(i64::MAX) {
                return Err(MarketRuleError::Overflow);
            }
            Ok(Price(adj as i64))
        }
        None => {
            let CorporateAction::CashDividend {
                paise_per_share, ..
            } = action
            else {
                unreachable!()
            };
            let adj = price
                .0
                .checked_sub(paise_per_share)
                .ok_or(MarketRuleError::Overflow)?;
            if adj <= 0 {
                return Err(MarketRuleError::NonPositiveAdjustedPrice);
            }
            Ok(Price(adj))
        }
    }
}

/// Requested fee-schedule category resolved without adding new
/// `FeePolicyVersion` enum variants (preserving `event-journal` schema).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FeeScheduleRequest {
    LegacyCompatibility,
    NseCashIntraday,
    NseCashDelivery,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FeeScheduleRejection {
    PreEffectiveDateUnverified,
    DeliveryScheduleNotModeled,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FeeScheduleResolution {
    Resolved {
        policy: FeePolicyVersion,
        effective_from: EffectiveDate,
        circular_ref: &'static str,
    },
    Unsupported(FeeScheduleRejection),
}

pub fn resolve_fee_schedule(
    date: EffectiveDate,
    request: FeeScheduleRequest,
) -> FeeScheduleResolution {
    match request {
        FeeScheduleRequest::LegacyCompatibility => FeeScheduleResolution::Resolved {
            policy: FeePolicyVersion::LegacyShare20V1,
            effective_from: EffectiveDate {
                year: 2024,
                month: 1,
                day: 1,
            },
            circular_ref: "legacy-share-20-v1",
        },
        FeeScheduleRequest::NseCashIntraday => {
            if date >= NSE_FEE_2024_EFFECTIVE_DATE {
                FeeScheduleResolution::Resolved {
                    policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
                    effective_from: NSE_FEE_2024_EFFECTIVE_DATE,
                    circular_ref: "SEBI/HO/MRD/TPD-1/P/CIR/2024/92;NSE/FA/64232",
                }
            } else {
                FeeScheduleResolution::Unsupported(FeeScheduleRejection::PreEffectiveDateUnverified)
            }
        }
        FeeScheduleRequest::NseCashDelivery => {
            FeeScheduleResolution::Unsupported(FeeScheduleRejection::DeliveryScheduleNotModeled)
        }
    }
}


// ============================================================================
// PT-02 / K-019: Market coverage & data-fidelity contracts
// ============================================================================

/// Instrument class for explicit market coverage contracts.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MarketInstrumentClass {
    NseCash,
    NseIndex,
    NseFuture,
    NseOption,
    BseCash,
    BseIndex,
}

/// Data fidelity level for a market observation.
/// Zero fabricated data: every variant represents a real observation state.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum DataFidelity {
    ObservedTrade,
    ObservedQuote,
    LtpSnapshot,
    Indicative,
    Delayed,
    Missing,
}

/// Market coverage contract: declares which instrument classes and data
/// fidelity levels are supported for a given market session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketCoverageContract {
    pub instrument_class: MarketInstrumentClass,
    pub supported_fidelities: [bool; 6],
    pub max_depth_levels: usize,
    pub supports_candles: bool,
    pub supports_order_book: bool,
}

impl MarketCoverageContract {
    pub fn supports_fidelity(&self, fidelity: DataFidelity) -> bool {
        self.supported_fidelities[fidelity as usize]
    }

    pub fn is_trade_capable(&self) -> bool {
        self.supported_fidelities[DataFidelity::ObservedTrade as usize]
    }
}

/// Error type for market coverage validation.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum MarketCoverageError {
    #[error("unsupported data fidelity: {0:?}")]
    UnsupportedFidelity(DataFidelity),
    #[error("fabricated data detected: indicative/delayed cannot coexist with observed trade")]
    FabricatedDataDetected,
    #[error("invalid depth levels: got {got}, max {max}")]
    InvalidDepthLevels { got: usize, max: usize },
}

/// Whether the contract advertises at least one real observation fidelity.
fn has_observation_fidelity(contract: &MarketCoverageContract) -> bool {
    contract.supports_fidelity(DataFidelity::ObservedTrade)
        || contract.supports_fidelity(DataFidelity::ObservedQuote)
        || contract.supports_fidelity(DataFidelity::LtpSnapshot)
}

/// Validate that a market coverage contract does not claim fabricated data
/// and that depth, order book, candle, and fidelity settings are consistent.
/// Fails closed on any inconsistency.
pub fn validate_market_coverage(contract: &MarketCoverageContract) -> Result<(), MarketCoverageError> {
    // Indicative/delayed data must never be presented as observed trades or quotes.
    if (contract.supports_fidelity(DataFidelity::Indicative)
        || contract.supports_fidelity(DataFidelity::Delayed))
        && (contract.supports_fidelity(DataFidelity::ObservedTrade)
            || contract.supports_fidelity(DataFidelity::ObservedQuote))
    {
        return Err(MarketCoverageError::FabricatedDataDetected);
    }
    // Depth levels require an order book.
    if !contract.supports_order_book && contract.max_depth_levels > 0 {
        return Err(MarketCoverageError::InvalidDepthLevels {
            got: contract.max_depth_levels,
            max: 0,
        });
    }
    // An order book with no depth levels is meaningless.
    if contract.supports_order_book && contract.max_depth_levels == 0 {
        return Err(MarketCoverageError::InvalidDepthLevels {
            got: 0,
            max: 0,
        });
    }
    // An order book requires observed-quote fidelity.
    if contract.supports_order_book
        && !contract.supports_fidelity(DataFidelity::ObservedQuote)
    {
        return Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedQuote));
    }
    // ObservedQuote fidelity requires an order book.
    if contract.supports_fidelity(DataFidelity::ObservedQuote)
        && !contract.supports_order_book
    {
        return Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedQuote));
    }
    // Depth levels are bounded above.
    if contract.max_depth_levels > MAX_DEPTH_LEVELS {
        return Err(MarketCoverageError::InvalidDepthLevels {
            got: contract.max_depth_levels,
            max: MAX_DEPTH_LEVELS,
        });
    }
    // Candles require at least one real observation fidelity.
    if contract.supports_candles && !has_observation_fidelity(contract) {
        return Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedTrade));
    }
    Ok(())
}

/// Default coverage contracts for each instrument class.
pub fn default_coverage(instrument_class: MarketInstrumentClass) -> MarketCoverageContract {
    match instrument_class {
        MarketInstrumentClass::NseCash => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [true, true, true, false, false, true],
            max_depth_levels: 5,
            supports_candles: true,
            supports_order_book: true,
        },
        MarketInstrumentClass::NseIndex => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [false, false, true, true, true, true],
            max_depth_levels: 0,
            supports_candles: true,
            supports_order_book: false,
        },
        MarketInstrumentClass::NseFuture => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [true, true, true, false, false, true],
            max_depth_levels: 5,
            supports_candles: true,
            supports_order_book: true,
        },
        MarketInstrumentClass::NseOption => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [true, true, true, false, false, true],
            max_depth_levels: 5,
            supports_candles: true,
            supports_order_book: true,
        },
        MarketInstrumentClass::BseCash => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [true, true, true, false, false, true],
            max_depth_levels: 5,
            supports_candles: true,
            supports_order_book: true,
        },
        MarketInstrumentClass::BseIndex => MarketCoverageContract {
            instrument_class,
            supported_fidelities: [false, false, true, true, true, true],
            max_depth_levels: 0,
            supports_candles: true,
            supports_order_book: false,
        },
    }
}
