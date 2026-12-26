//! Port for persisting verified research dossiers (tantra-agent gap 0023).

use serde::{Deserialize, Serialize};
use tantra_research::{DossierId, ResearchDossier, VerificationStatus};

use crate::SessionId;

/// Outcome of publishing a dossier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PublishedDossier {
    /// Id of the stored dossier.
    pub dossier_id: DossierId,
    /// Status claimed by the agent's receipt.
    pub claimed_status: VerificationStatus,
    /// Status after the store's own verification.
    pub effective_status: VerificationStatus,
    /// Evidence items the store verified.
    pub checked: Vec<String>,
    /// Evidence items the store could not verify.
    pub unverifiable: Vec<String>,
}

/// Dossier sink failures.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum DossierSinkError {
    /// The receipt cites evidence that does not exist.
    #[error("unbacked claim: {0}")]
    UnbackedClaim(String),
    /// The request is invalid.
    #[error("invalid dossier request: {0}")]
    Invalid(String),
    /// Dossier not found.
    #[error("dossier not found: {0}")]
    NotFound(String),
    /// Capability not available.
    #[error("{capability} unavailable (see {gap_ref})")]
    Unavailable {
        /// Missing capability.
        capability: &'static str,
        /// Gap document reference.
        gap_ref: &'static str,
    },
    /// Storage failure.
    #[error("dossier storage error: {0}")]
    Storage(String),
}

/// Where verified research dossiers are persisted; implemented by the tantra-runtime composition root
/// (caller-scoped via the session → caller binding), tantra-agent gap 0023 / tantra-runtime gap 0049.
#[async_trait::async_trait]
pub trait DossierSinkPort: Send + Sync {
    /// Persist a dossier along with the data reference IDs verified in the caller's MCP session.
    async fn publish_dossier(
        &self,
        session: Option<SessionId>,
        dossier: ResearchDossier,
        attested_data_refs: &[String],
    ) -> Result<PublishedDossier, DossierSinkError>;

    /// Read a dossier by id.
    async fn get_dossier(
        &self,
        session: Option<SessionId>,
        dossier_id: DossierId,
    ) -> Result<ResearchDossier, DossierSinkError>;
}

/// Lifecycle status of a step in an active research workflow (tantra-runtime gap 0047).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResearchStepStatus {
    /// Step is actively executing.
    Running,
    /// Step completed cleanly.
    Completed,
    /// Step failed.
    Failed,
}

/// Incremental progress notification emitted during a research workflow (tantra-runtime gap 0047).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchProgressEvent {
    /// Canonical step identifier (`1..=128` chars).
    pub step: String,
    /// Current lifecycle status of the step.
    pub status: ResearchStepStatus,
    /// Human-readable status summary (`<= 1024` chars).
    pub message: String,
    /// Optional completion fraction in `[0, 1]`.
    pub fraction: Option<rust_decimal::Decimal>,
}

/// Sink receiving incremental research step progress notifications; implemented by the
/// tantra-runtime composition root (tantra-runtime gap 0047).
#[async_trait::async_trait]
pub trait ResearchProgressSink: Send + Sync {
    /// Report progress for a research step within `session`.
    async fn report_progress(
        &self,
        session: Option<SessionId>,
        event: ResearchProgressEvent,
    ) -> Result<(), DossierSinkError>;
}
