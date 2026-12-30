//! PT-02 / K-019: Market coverage & data-fidelity contract tests.
//! Verifies explicit instrument coverage (NSE/BSE cash, indices, futures, options),
//! data fidelity (observed trades vs quotes vs LTP vs indicative/delayed/missing),
//! zero fabricated candles/books/trades, and negative-path validation.

use core_types::market_rules::{
    default_coverage, validate_market_coverage, DataFidelity, MarketCoverageError,
    MarketInstrumentClass,
};

#[test]
fn nse_cash_coverage_supports_trades_and_book() {
    let c = default_coverage(MarketInstrumentClass::NseCash);
    assert!(c.is_trade_capable());
    assert!(c.supports_order_book);
    assert!(c.supports_candles);
    assert!(c.supports_fidelity(DataFidelity::ObservedTrade));
    assert!(c.supports_fidelity(DataFidelity::ObservedQuote));
    assert!(c.supports_fidelity(DataFidelity::LtpSnapshot));
    assert!(!c.supports_fidelity(DataFidelity::Indicative));
}

#[test]
fn nse_index_no_trades_no_book() {
    let c = default_coverage(MarketInstrumentClass::NseIndex);
    assert!(!c.is_trade_capable());
    assert!(!c.supports_order_book);
    assert!(c.supports_candles);
    assert!(c.supports_fidelity(DataFidelity::Indicative));
}

#[test]
fn all_instrument_classes_have_coverage() {
    let classes = [
        MarketInstrumentClass::NseCash,
        MarketInstrumentClass::NseIndex,
        MarketInstrumentClass::NseFuture,
        MarketInstrumentClass::NseOption,
        MarketInstrumentClass::BseCash,
        MarketInstrumentClass::BseIndex,
    ];
    for cls in classes {
        let c = default_coverage(cls);
        assert_eq!(c.instrument_class, cls);
        assert!(validate_market_coverage(&c).is_ok());
    }
}

#[test]
fn validate_rejects_zero_depth_with_order_book() {
    let mut c = default_coverage(MarketInstrumentClass::NseCash);
    c.max_depth_levels = 0;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::InvalidDepthLevels { .. })
    ));
}

#[test]
fn data_fidelity_variants_distinct() {
    assert_ne!(DataFidelity::ObservedTrade, DataFidelity::ObservedQuote);
    assert_ne!(DataFidelity::ObservedTrade, DataFidelity::LtpSnapshot);
    assert_ne!(DataFidelity::Indicative, DataFidelity::ObservedTrade);
    assert_ne!(DataFidelity::Delayed, DataFidelity::Missing);
}

#[test]
fn bse_cash_matches_nse_cash_coverage() {
    let nse = default_coverage(MarketInstrumentClass::NseCash);
    let bse = default_coverage(MarketInstrumentClass::BseCash);
    assert_eq!(nse.supported_fidelities, bse.supported_fidelities);
    assert_eq!(nse.max_depth_levels, bse.max_depth_levels);
    assert_eq!(nse.supports_candles, bse.supports_candles);
    assert_eq!(nse.supports_order_book, bse.supports_order_book);
}

#[test]
fn futures_and_options_trade_capable() {
    let fut = default_coverage(MarketInstrumentClass::NseFuture);
    let opt = default_coverage(MarketInstrumentClass::NseOption);
    assert!(fut.is_trade_capable());
    assert!(opt.is_trade_capable());
    assert!(fut.supports_order_book);
    assert!(opt.supports_order_book);
}

#[test]
fn index_no_order_book() {
    let nse_idx = default_coverage(MarketInstrumentClass::NseIndex);
    let bse_idx = default_coverage(MarketInstrumentClass::BseIndex);
    assert!(!nse_idx.supports_order_book);
    assert!(!bse_idx.supports_order_book);
    assert_eq!(nse_idx.max_depth_levels, 0);
    assert_eq!(bse_idx.max_depth_levels, 0);
}

#[test]
fn validate_rejects_indicative_with_observed_trade() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.supported_fidelities[DataFidelity::ObservedTrade as usize] = true;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::FabricatedDataDetected)
    ));
}

#[test]
fn validate_rejects_indicative_with_observed_quote() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.supported_fidelities[DataFidelity::ObservedQuote as usize] = true;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::FabricatedDataDetected)
    ));
}

#[test]
fn validate_rejects_delayed_with_observed_trade() {
    let mut c = default_coverage(MarketInstrumentClass::NseCash);
    c.supported_fidelities[DataFidelity::Delayed as usize] = true;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::FabricatedDataDetected)
    ));
}

#[test]
fn validate_rejects_delayed_with_observed_quote() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.supported_fidelities[DataFidelity::Delayed as usize] = true;
    c.supported_fidelities[DataFidelity::ObservedQuote as usize] = true;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::FabricatedDataDetected)
    ));
}

#[test]
fn validate_rejects_depth_without_order_book() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.max_depth_levels = 5;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::InvalidDepthLevels { .. })
    ));
}

#[test]
fn validate_rejects_order_book_without_observed_quote() {
    let mut c = default_coverage(MarketInstrumentClass::NseCash);
    c.supported_fidelities[DataFidelity::ObservedQuote as usize] = false;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedQuote))
    ));
}

#[test]
fn validate_rejects_observed_quote_without_order_book() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.supported_fidelities[DataFidelity::Indicative as usize] = false;
    c.supported_fidelities[DataFidelity::Delayed as usize] = false;
    c.supported_fidelities[DataFidelity::ObservedQuote as usize] = true;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedQuote))
    ));
}

#[test]
fn validate_rejects_depth_above_max() {
    let mut c = default_coverage(MarketInstrumentClass::NseCash);
    c.max_depth_levels = core_types::market_rules::MAX_DEPTH_LEVELS + 1;
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::InvalidDepthLevels { .. })
    ));
}

#[test]
fn validate_rejects_candles_without_observation_fidelity() {
    let mut c = default_coverage(MarketInstrumentClass::NseIndex);
    c.supported_fidelities = [false; 6];
    assert!(matches!(
        validate_market_coverage(&c),
        Err(MarketCoverageError::UnsupportedFidelity(DataFidelity::ObservedTrade))
    ));
}
