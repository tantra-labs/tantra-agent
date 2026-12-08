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
/// (caller-scoped via the session → caller binding), tantra-agent gap 0023.
#[async_trait::async_trait]
pub trait DossierSinkPort: Send + Sync {
    /// Persist a dossier.
    async fn publish_dossier(
        &self,
        session: Option<SessionId>,
        dossier: ResearchDossier,
    ) -> Result<PublishedDossier, DossierSinkError>;

    /// Read a dossier by id.
    async fn get_dossier(
        &self,
        session: Option<SessionId>,
        dossier_id: DossierId,
    ) -> Result<ResearchDossier, DossierSinkError>;
}
