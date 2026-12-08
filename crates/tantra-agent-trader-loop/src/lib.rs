//! Async trader loop per strategy instance.
//!
//! Coordinates the closed-grammar decision loop: builds a trading-decision
//! prompt via [`tantra_agent_core::prompt`], calls the configured [`LlmProvider`],
//! and pushes the raw response through [`DecisionParser`]'s validation before
//! the pre-trade [`tantra_risk::RiskEngine`] gate (the parser's validation step
//! is always wired in — nothing bypasses straight to the risk gate).
//!
//! Optionally ([`TraderLoop::with_decision_audit`]) every decision is appended
//! to the hash-chained decision audit WAL before risk evaluation and its risk
//! outcome recorded after; audit write failures fail the turn closed.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use tantra_agent_core::prompt::render_trading_decision_system_prompt;
use tantra_agent_core::{DecisionError, DecisionParser};
use tantra_agent_llm::{LlmError, LlmProvider};
use tantra_agent_replay::{DecisionAuditWriter, LlmAuditRecord, ReplayError, RiskOutcome};
use tantra_core::{Decision, Price, PriceBand};
use tantra_risk::{RiskEngine, RiskLimits, RiskRefusal};

/// Errors that can occur while running a trader loop.
#[derive(Debug, thiserror::Error)]
pub enum TraderError {
    /// LLM transport or parse failure.
    #[error("llm: {0}")]
    Llm(#[from] LlmError),
    /// Closed-grammar decision validation failure.
    #[error("decision: {0}")]
    Decision(#[from] DecisionError),
    /// Decision audit persistence failure (fail closed).
    #[error("audit: {0}")]
    Audit(#[from] ReplayError),
}

/// Configuration for an async trader loop.
pub struct TraderConfig {
    /// Strategy / loop identifier
    pub name: String,
    /// Trading universe symbols
    pub universe: Vec<String>,
    /// Language model provider
    pub llm: Arc<dyn LlmProvider>,
    /// Pre-trade risk limits
    pub risk_limits: RiskLimits,
}

/// Strategy trader loop coordinating LLM generation and risk gate evaluation.
pub struct TraderLoop {
    /// Loop configuration
    pub config: TraderConfig,
    /// Closed-grammar decision parser (validates every model response).
    pub parser: DecisionParser,
    audit: Option<(Arc<dyn DecisionAuditWriter>, SamplingFingerprint)>,
}

/// Operator-configured sampling values of the provider, recorded in the audit
/// record (never invented).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SamplingFingerprint {
    /// Sampling temperature.
    pub temperature: Decimal,
    /// Sampling seed.
    pub seed: u64,
}

impl TraderLoop {
    /// Create a new trader loop with the specified configuration.
    pub fn new(config: TraderConfig) -> Self {
        Self {
            config,
            parser: DecisionParser::new(),
            audit: None,
        }
    }

    /// Attach a decision audit WAL; [`TraderLoop::run`] then persists every
    /// decision and its risk outcome, failing closed on write errors.
    pub fn with_decision_audit(
        mut self,
        writer: Arc<dyn DecisionAuditWriter>,
        sampling: SamplingFingerprint,
    ) -> Self {
        self.audit = Some((writer, sampling));
        self
    }

    /// Build the trading-decision system prompt for this loop.
    pub fn build_prompt(&self) -> String {
        render_trading_decision_system_prompt(&self.config.name, &self.config.universe)
    }

    /// Evaluates a parsed AI/LLM decision against the parser's validation and
    /// then the [`tantra_risk::RiskEngine`] pre-trade gate.
    #[allow(clippy::result_large_err)]
    pub fn evaluate_decision(
        &self,
        decision: &Decision,
        risk_engine: &mut RiskEngine,
        now: DateTime<Utc>,
    ) -> Result<(), RiskRefusal> {
        // Wire the parser's validation step in (0004 §3 Phase 1): a decision
        // must pass closed-grammar validation before the risk gate sees it.
        match self.parser.evaluate_with_risk(decision, risk_engine, now) {
            Ok(()) => Ok(()),
            Err(DecisionError::RiskRejected(refusal)) => Err(refusal),
            Err(other) => Err(RiskRefusal::InvalidOrder {
                error: other.to_string(),
            }),
        }
    }

    /// Run one closed-grammar decision turn: build prompt → generate → parse
    /// and validate structurally. Reference price / band grounding is optional
    /// and passed through when the caller has market context.
    pub async fn run_decision(
        &self,
        reference_price: Option<Price>,
        price_band: Option<&PriceBand>,
    ) -> Result<Decision, TraderError> {
        let prompt = self.build_prompt();
        tracing::info!(name = %self.config.name, "trader loop decision turn");
        let (_raw_response, decision) = self.config.llm.generate(&prompt).await?;
        self.parser
            .validate_decision(&decision, reference_price, price_band)?;
        Ok(decision)
    }

    /// Run one decision turn with explicit market context, reference price, and circuit
    /// band grounding (Gap 0021), pushing the validated decision through `risk_engine`.
    #[allow(clippy::result_large_err)]
    pub async fn run_with_context(
        &self,
        risk_engine: &mut RiskEngine,
        now: DateTime<Utc>,
        market_context_json: &str,
        reference_price: Option<Price>,
        price_band: Option<&PriceBand>,
    ) -> Result<Decision, TraderError> {
        let Some((writer, sampling)) = &self.audit else {
            let decision = self.run_decision(reference_price, price_band).await?;
            self.parser
                .evaluate_with_risk(&decision, risk_engine, now)?;
            tracing::info!(name = %self.config.name, decision = ?decision, "decision passed risk gate");
            return Ok(decision);
        };

        let prompt = self.build_prompt();
        tracing::info!(name = %self.config.name, "trader loop decision turn");
        let (raw_response, decision) = self.config.llm.generate(&prompt).await?;
        let chained = writer
            .append_decision(LlmAuditRecord::new(
                now,
                self.config.llm.model_name(),
                sampling.temperature,
                sampling.seed,
                market_context_json,
                prompt,
                raw_response,
                decision.clone(),
            ))
            .await?;

        let result = self
            .parser
            .validate_decision(&decision, reference_price, price_band)
            .and_then(|()| self.parser.evaluate_with_risk(&decision, risk_engine, now));
        let outcome = match &result {
            Ok(()) => RiskOutcome::Passed,
            Err(DecisionError::RiskRejected(r)) => RiskOutcome::Refused { refusal: r.clone() },
            Err(e) => RiskOutcome::ValidationFailed {
                error: e.to_string(),
            },
        };
        writer
            .record_risk_outcome(chained.record_hash, now, outcome)
            .await?;
        tracing::info!(
            name = %self.config.name,
            sequence = chained.sequence_number,
            record_hash = %chained.record_hash_hex(),
            passed = result.is_ok(),
            "decision audited"
        );
        result?;
        Ok(decision)
    }

    /// Run one decision turn and push the result through the pre-trade risk gate.
    ///
    /// With a decision audit attached ([`TraderLoop::with_decision_audit`]) the
    /// decision is persisted before any risk check and the risk outcome is
    /// persisted afterwards; a failed audit write fails the turn (fail closed).
    #[allow(clippy::result_large_err)]
    pub async fn run(
        &self,
        risk_engine: &mut RiskEngine,
        now: DateTime<Utc>,
    ) -> Result<Decision, TraderError> {
        self.run_with_context(risk_engine, now, "{}", None, None)
            .await
    }
}
