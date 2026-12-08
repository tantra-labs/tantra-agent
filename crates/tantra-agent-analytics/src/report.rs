//! Combined performance report.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tantra_core::{EquitySummary, PerformanceSummary, TradeSummary};

use crate::AnalyticsError;

use crate::Result;
use crate::equity_stats::EquityStats;
use crate::round_trip::RoundTrip;
use crate::trade_stats::TradeStats;

/// A complete performance report: trade stats plus equity stats.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PerformanceReport {
    /// Aggregate trade statistics.
    pub trades: TradeStats,
    /// Equity curve statistics.
    pub equity: EquityStats,
}

/// Money conversion at the f64 -> `Decimal` boundary: non-finite or
/// unrepresentable values are rejected; otherwise rounded to 8 decimal places.
fn money(field: &'static str, value: f64) -> Result<Decimal> {
    if !value.is_finite() {
        return Err(AnalyticsError::NonRepresentableMoney { field, value });
    }
    Decimal::try_from(value)
        .map(|d| d.round_dp(8))
        .map_err(|_| AnalyticsError::NonRepresentableMoney { field, value })
}

fn opt_money(field: &'static str, value: Option<f64>) -> Result<Option<Decimal>> {
    value.map(|v| money(field, v)).transpose()
}

impl PerformanceReport {
    /// Converts to the pure `tantra-core` wire DTO.
    ///
    /// Money fields (`gross_profit`, `gross_loss`, `avg_win`, `avg_loss`,
    /// `total_pnl`, `expectancy`, `total_fees`, `max_drawdown`) are converted
    /// from `f64` to `Decimal` via `Decimal::try_from` then `round_dp(8)`.
    /// Non-finite or out-of-range money values yield
    /// [`AnalyticsError::NonRepresentableMoney`]. Counts widen to `u64`; ratio
    /// statistics are passed through unchanged as `f64`.
    pub fn to_summary(&self) -> Result<PerformanceSummary> {
        let t = &self.trades;
        let e = &self.equity;
        Ok(PerformanceSummary {
            trades: TradeSummary {
                n_trades: t.n_trades as u64,
                n_wins: t.n_wins as u64,
                n_losses: t.n_losses as u64,
                n_flat: t.n_flat as u64,
                win_rate: t.win_rate,
                gross_profit: money("gross_profit", t.gross_profit)?,
                gross_loss: money("gross_loss", t.gross_loss)?,
                profit_factor: t.profit_factor,
                avg_win: opt_money("avg_win", t.avg_win)?,
                avg_loss: opt_money("avg_loss", t.avg_loss)?,
                total_pnl: money("total_pnl", t.total_pnl)?,
                expectancy: money("expectancy", t.expectancy)?,
                total_fees: money("total_fees", t.total_fees)?,
            },
            equity: EquitySummary {
                n_periods: e.n_periods as u64,
                total_return: e.total_return,
                annualized_return: e.annualized_return,
                annualized_volatility: e.annualized_volatility,
                sharpe: e.sharpe,
                sortino: e.sortino,
                max_drawdown: money("max_drawdown", e.max_drawdown)?,
                max_drawdown_pct: e.max_drawdown_pct,
                calmar: e.calmar,
            },
        })
    }

    /// Builds a report from round trips and a return series.
    pub fn from_returns(
        trades: &[RoundTrip],
        returns: &[f64],
        periods_per_year: f64,
        risk_free_per_period: f64,
    ) -> Result<Self> {
        Ok(Self {
            trades: TradeStats::from_round_trips(trades)?,
            equity: EquityStats::from_returns(returns, periods_per_year, risk_free_per_period)?,
        })
    }

    /// Builds a report from round trips and an equity curve.
    pub fn from_equity_curve(
        trades: &[RoundTrip],
        equity: &[f64],
        periods_per_year: f64,
        risk_free_per_period: f64,
    ) -> Result<Self> {
        Ok(Self {
            trades: TradeStats::from_round_trips(trades)?,
            equity: EquityStats::from_equity_curve(equity, periods_per_year, risk_free_per_period)?,
        })
    }
}
