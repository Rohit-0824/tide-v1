//! Contract tests for V6-12 / V6-35 market rules, exchange calendar, CAS
//! timelines, corporate actions, and effective-date fee selection.

use core_types::fees::FeePolicyVersion;
use core_types::market_rules::{
    adjust_historical_price, adjust_position_lot, admit_order_for_session, cas_rule_for_date,
    day_of_week, ist_date_time_from_epoch_ms, market_session_state, resolve_fee_schedule,
    CasEligibility, CasRuleVersion, CorporateAction, DaySchedule, ExchangeCalendar,
    FeeScheduleRejection, FeeScheduleRequest, FeeScheduleResolution, IstTimeSeconds,
    MarketRuleError, MarketSessionState, OrderAdmissionDecision, OrderAdmissionRejection,
    RuleOrderType, TickRuleInput,
};
use core_types::rules::{nse_cash_tick_rule_for_date, EffectiveDate, NseCashTickRuleVersion};
use core_types::{Money, Price, Qty};

fn sample_calendar() -> ExchangeCalendar {
    let mut cal = ExchangeCalendar::new(
        "nse-2026-v1",
        EffectiveDate::new(2026, 1, 1).unwrap(),
        EffectiveDate::new(2026, 12, 31).unwrap(),
    )
    .unwrap();
    // 2026-10-02 is Gandhi Jayanti (Friday).
    cal.add_holiday(EffectiveDate::new(2026, 10, 2).unwrap(), "Gandhi Jayanti")
        .unwrap();
    // Exceptional evening Muhurat session on a Sunday.
    cal.add_exceptional_session(
        EffectiveDate::new(2026, 11, 8).unwrap(),
        "Muhurat Trading",
        IstTimeSeconds::from_hms(18, 0, 0).unwrap(),
        IstTimeSeconds::from_hms(19, 0, 0).unwrap(),
        false,
    )
    .unwrap();
    cal
}

#[test]
fn epoch_ms_to_ist_handles_midnight_rollover_and_leap_day() {
    // 2024-02-28T18:30:00Z == 2024-02-29T00:00:00 IST (leap day rollover).
    let (d, t) = ist_date_time_from_epoch_ms(1_709_145_000_000).unwrap();
    assert_eq!(d, EffectiveDate::new(2024, 2, 29).unwrap());
    assert_eq!(t.as_seconds(), 0);

    // 2026-12-07 is Monday (day_of_week == 1).
    let dec7 = EffectiveDate::new(2026, 12, 7).unwrap();
    assert_eq!(day_of_week(dec7), 1);
    // 1970-01-01T00:00:00Z == 1970-01-01T05:30:00 IST (before 1900 check passes).
    assert_eq!(
        ist_date_time_from_epoch_ms(0),
        Some((
            EffectiveDate::new(1970, 1, 1).unwrap(),
            IstTimeSeconds::from_hms(5, 30, 0).unwrap()
        ))
    );
}

#[test]
fn calendar_distinguishes_holiday_weekend_exceptional_and_unverified_dates() {
    let cal = sample_calendar();
    assert_eq!(
        cal.day_schedule(EffectiveDate::new(2026, 10, 2).unwrap()),
        DaySchedule::HolidayClosed {
            label: "Gandhi Jayanti".to_owned()
        }
    );
    // 2026-12-06 is Sunday.
    assert_eq!(
        cal.day_schedule(EffectiveDate::new(2026, 12, 6).unwrap()),
        DaySchedule::WeekendClosed
    );
    // Out-of-coverage date fails closed to UnverifiedClosed.
    assert_eq!(
        cal.day_schedule(EffectiveDate::new(2027, 1, 4).unwrap()),
        DaySchedule::UnverifiedClosed
    );
    let muhurat = EffectiveDate::new(2026, 11, 8).unwrap();
    assert_eq!(
        market_session_state(
            muhurat,
            IstTimeSeconds::from_hms(18, 30, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible
        ),
        MarketSessionState::Continuous
    );
    assert_eq!(
        market_session_state(
            muhurat,
            IstTimeSeconds::from_hms(10, 0, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible
        ),
        MarketSessionState::Closed
    );
}

#[test]
fn pre_open_random_close_matching_and_buffer_fail_closed() {
    let cal = sample_calendar();
    let d = EffectiveDate::new(2026, 12, 7).unwrap();
    assert_eq!(
        market_session_state(d, IstTimeSeconds::from_hms(9, 2, 0).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::PreOpenOrderEntry
    );
    assert_eq!(
        market_session_state(d, IstTimeSeconds::from_hms(9, 7, 30).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::PreOpenRandomClose
    );
    assert_eq!(
        market_session_state(d, IstTimeSeconds::from_hms(9, 9, 0).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::PreOpenMatching
    );
    assert_eq!(
        market_session_state(d, IstTimeSeconds::from_hms(9, 13, 0).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::PreOpenBuffer
    );
    assert_eq!(
        market_session_state(d, IstTimeSeconds::from_hms(9, 15, 0).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::Continuous
    );
}

#[test]
fn cas_effective_date_boundaries_and_fno_eligibility() {
    let cal = sample_calendar();
    let pre_cas = EffectiveDate::new(2026, 7, 31).unwrap();
    let initial_cas = EffectiveDate::new(2026, 8, 3).unwrap();
    let revised_cas = EffectiveDate::new(2026, 12, 7).unwrap();

    assert_eq!(cas_rule_for_date(pre_cas), CasRuleVersion::PreCasVwapOnly);
    assert_eq!(cas_rule_for_date(initial_cas), CasRuleVersion::CasPhase1Initial2026Aug03);
    assert_eq!(cas_rule_for_date(revised_cas), CasRuleVersion::CasRevised2026Dec07);

    // Revised CAS (NSE/CMTR/77355): 15:30-15:31 ref, 15:31-15:36 entry, 15:36-15:40 limit-only.
    assert_eq!(
        market_session_state(revised_cas, IstTimeSeconds::from_hms(15, 30, 30).unwrap(), &cal, CasEligibility::FnoCashEligible),
        MarketSessionState::ClosingAuctionReference
    );
    assert_eq!(
        market_session_state(revised_cas, IstTimeSeconds::from_hms(15, 32, 0).unwrap(), &cal, CasEligibility::FnoCashEligible),
        MarketSessionState::ClosingAuctionOrderEntry
    );
    assert_eq!(
        market_session_state(revised_cas, IstTimeSeconds::from_hms(15, 37, 0).unwrap(), &cal, CasEligibility::FnoCashEligible),
        MarketSessionState::ClosingAuctionLimitOnly
    );
    // Non-F&O cash stock skips CAS at 15:32.
    assert_eq!(
        market_session_state(revised_cas, IstTimeSeconds::from_hms(15, 32, 0).unwrap(), &cal, CasEligibility::NonFnoCash),
        MarketSessionState::Closed
    );
}

#[test]
fn order_admission_enforces_session_reduce_only_and_tick_alignment() {
    let cal = sample_calendar();
    let d = EffectiveDate::new(2026, 12, 7).unwrap();

    // Limit-only CAS window rejects Market orders even when reduce_only=true.
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(15, 37, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Market,
            None,
            Qty(10),
            TickRuleInput::ReferencePrice(Price(150_000)),
            true,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::MarketOrderDisallowedInLimitOnlyWindow)
    );
    // Random-close window rejects even reduce_only Limit orders.
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(9, 7, 15).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Limit,
            Some(Price(150_010)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(150_000)),
            true,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::SessionClosed(
            MarketSessionState::PreOpenRandomClose
        ))
    );
    // Misaligned tick rejected vs aligned tick admitted (and explicit tick override supported).
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(10, 0, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Limit,
            Some(Price(150_005)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(150_000)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::TickMisaligned)
    );
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(10, 0, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Limit,
            Some(Price(150_005)),
            Qty(10),
            TickRuleInput::ExplicitTick(Price(1)),
            false,
        ),
        OrderAdmissionDecision::Admitted(MarketSessionState::Continuous)
    );
    // Market orders must reject Some(order_price) fail-closed and admit None.
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(10, 0, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Market,
            Some(Price(150_000)),
            Qty(10),
            TickRuleInput::ReferencePrice(Price(150_000)),
            false,
        ),
        OrderAdmissionDecision::Rejected(OrderAdmissionRejection::InvalidPrice)
    );
    assert_eq!(
        admit_order_for_session(
            d,
            IstTimeSeconds::from_hms(10, 0, 0).unwrap(),
            &cal,
            CasEligibility::FnoCashEligible,
            RuleOrderType::Market,
            None,
            Qty(10),
            TickRuleInput::ReferencePrice(Price(150_000)),
            false,
        ),
        OrderAdmissionDecision::Admitted(MarketSessionState::Continuous)
    );
}

#[test]
fn corporate_actions_distinguish_split_bonus_remainder_and_dividend() {
    let ex = EffectiveDate::new(2026, 6, 15).unwrap();

    // 1:1 bonus MUST double shares (multiplier 2/1), NOT be a no-op.
    let bonus = adjust_position_lot(
        Qty(10),
        Money(100_000),
        CorporateAction::Bonus {
            ex_date: ex,
            bonus_shares: 1,
            per_held_shares: 1,
        },
    )
    .unwrap();
    assert_eq!(bonus.adjusted_qty, Qty(20));
    assert_eq!(bonus.total_cost, Money(100_000));
    assert_eq!(bonus.fractional_remainder_num, 0);

    // 3:2 split on 15 shares = 22.5 -> 22 whole + 1/2 remainder, cost conserved.
    let split = adjust_position_lot(
        Qty(15),
        Money(150_000),
        CorporateAction::Split {
            ex_date: ex,
            new_shares: 3,
            old_shares: 2,
        },
    )
    .unwrap();
    assert_eq!(split.adjusted_qty, Qty(22));
    assert_eq!(split.fractional_remainder_num, 1);
    assert_eq!(split.fractional_den, 2);
    assert_eq!(split.total_cost, Money(150_000));

    // Cash dividend credits exact paise; historical price adjustment fails closed if <= 0.
    let div = CorporateAction::CashDividend {
        ex_date: ex,
        paise_per_share: 1_500,
    };
    let div_pos = adjust_position_lot(Qty(10), Money(100_000), div).unwrap();
    assert_eq!(div_pos.cash_credit, Money(15_000));
    assert_eq!(adjust_historical_price(Price(5_000), div).unwrap(), Price(3_500));
    assert_eq!(
        adjust_historical_price(Price(1_500), div).unwrap_err(),
        MarketRuleError::NonPositiveAdjustedPrice
    );
}

#[test]
fn fee_schedule_and_tick_rules_select_by_effective_date() {
    assert_eq!(
        resolve_fee_schedule(EffectiveDate::new(2024, 9, 30).unwrap(), FeeScheduleRequest::NseCashIntraday),
        FeeScheduleResolution::Unsupported(FeeScheduleRejection::PreEffectiveDateUnverified)
    );
    assert_eq!(
        resolve_fee_schedule(EffectiveDate::new(2024, 10, 1).unwrap(), FeeScheduleRequest::NseCashIntraday),
        FeeScheduleResolution::Resolved {
            policy: FeePolicyVersion::NseCashIntradayEstimate2026V1,
            effective_from: EffectiveDate::new(2024, 10, 1).unwrap(),
            circular_ref: "SEBI/HO/MRD/TPD-1/P/CIR/2024/92;NSE/FA/64232",
        }
    );
    assert_eq!(
        resolve_fee_schedule(EffectiveDate::new(2026, 12, 22).unwrap(), FeeScheduleRequest::NseCashDelivery),
        FeeScheduleResolution::Unsupported(FeeScheduleRejection::DeliveryScheduleNotModeled)
    );
    assert_eq!(
        nse_cash_tick_rule_for_date(EffectiveDate::new(2025, 4, 14).unwrap()),
        NseCashTickRuleVersion::Pre2025April15V1
    );
    assert_eq!(
        nse_cash_tick_rule_for_date(EffectiveDate::new(2025, 4, 15).unwrap()),
        NseCashTickRuleVersion::SixTier2025April15V1
    );
}
