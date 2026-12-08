use rust_decimal_macros::dec;
use tantra_agent_analytics::{AnalyticsError, EquityStats, PerformanceReport, TradeStats};

fn report() -> PerformanceReport {
    PerformanceReport {
        trades: TradeStats {
            n_trades: 10,
            n_wins: 6,
            n_losses: 3,
            n_flat: 1,
            win_rate: 0.6,
            gross_profit: 1200.5,
            gross_loss: 400.25,
            profit_factor: Some(3.0),
            avg_win: Some(200.5),
            avg_loss: None,
            total_pnl: 800.25,
            expectancy: 80.025,
            total_fees: 12.5,
        },
        equity: EquityStats {
            n_periods: 252,
            total_return: 0.12,
            annualized_return: 0.11,
            annualized_volatility: 0.15,
            sharpe: Some(0.8),
            sortino: None,
            max_drawdown: 5000.0,
            max_drawdown_pct: 0.05,
            calmar: Some(2.2),
        },
    }
}

#[test]
fn converts_values() {
    let s = report().to_summary().unwrap();
    assert_eq!(s.trades.n_trades, 10);
    assert_eq!(s.trades.n_flat, 1);
    assert_eq!(s.trades.gross_profit, dec!(1200.5));
    assert_eq!(s.trades.gross_loss, dec!(400.25));
    assert_eq!(s.trades.avg_win, Some(dec!(200.5)));
    assert_eq!(s.trades.avg_loss, None);
    assert_eq!(s.trades.total_pnl, dec!(800.25));
    assert_eq!(s.trades.expectancy, dec!(80.025));
    assert_eq!(s.trades.total_fees, dec!(12.5));
    assert_eq!(s.trades.win_rate, 0.6);
    assert_eq!(s.trades.profit_factor, Some(3.0));
    assert_eq!(s.equity.n_periods, 252);
    assert_eq!(s.equity.max_drawdown, dec!(5000));
    assert_eq!(s.equity.sortino, None);
    assert_eq!(s.equity.calmar, Some(2.2));
}

#[test]
fn rounds_to_eight_places() {
    let mut r = report();
    r.trades.total_pnl = 0.1 + 0.2; // 0.30000000000000004
    let s = r.to_summary().unwrap();
    assert_eq!(s.trades.total_pnl, dec!(0.3));
}

#[test]
fn rejects_non_finite_money() {
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut r = report();
        r.trades.total_fees = bad;
        assert!(matches!(
            r.to_summary(),
            Err(AnalyticsError::NonRepresentableMoney {
                field: "total_fees",
                ..
            })
        ));
        let mut r = report();
        r.equity.max_drawdown = bad;
        assert!(matches!(
            r.to_summary(),
            Err(AnalyticsError::NonRepresentableMoney {
                field: "max_drawdown",
                ..
            })
        ));
        let mut r = report();
        r.trades.avg_win = Some(bad);
        assert!(r.to_summary().is_err());
    }
}
