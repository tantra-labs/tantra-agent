//! In-memory [`JobStore`] implementation for tests and as a fallback.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, RwLock};

use chrono::{DateTime, TimeZone, Utc};

use crate::jobs::cron::IST;
use crate::jobs::scheduler::Clock;
use crate::jobs::spec::{Job, JobId, JobResult, JobSpec, JobStatus};
use crate::jobs::store::{JobStore, JobStoreError};

/// In-memory job store with an optional injected clock (zero wall-clock reads when unclocked).
#[derive(Default, Clone)]
pub struct InMemoryJobStore {
    jobs: Arc<RwLock<HashMap<JobId, Job>>>,
    clock: Option<Clock>,
}

impl fmt::Debug for InMemoryJobStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InMemoryJobStore")
            .field("job_count", &self.jobs.read().unwrap().len())
            .field("has_clock", &self.clock.is_some())
            .finish()
    }
}

impl InMemoryJobStore {
    /// Construct an empty in-memory job store (timestamps default to epoch unless a clock or
    /// `record_run_at` is used).
    pub fn new() -> Self {
        Self::default()
    }

    /// Construct an empty in-memory job store using an injected deterministic clock.
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            jobs: Arc::new(RwLock::new(HashMap::new())),
            clock: Some(clock),
        }
    }

    fn current_time(&self) -> DateTime<Utc> {
        self.clock
            .as_ref()
            .map_or(DateTime::<Utc>::UNIX_EPOCH, |clock| clock())
    }
}

#[async_trait::async_trait]
impl JobStore for InMemoryJobStore {
    async fn create_job(&self, spec: &JobSpec) -> Result<JobId, JobStoreError> {
        let mut jobs = self.jobs.write().unwrap();
        if jobs.contains_key(&spec.id) {
            return Err(JobStoreError::AlreadyExists(spec.id.clone()));
        }
        jobs.insert(spec.id.clone(), Job::from_spec(spec.clone()));
        Ok(spec.id.clone())
    }

    async fn get_job(&self, id: &JobId) -> Result<Option<Job>, JobStoreError> {
        Ok(self.jobs.read().unwrap().get(id).cloned())
    }

    async fn list_jobs(&self) -> Result<Vec<Job>, JobStoreError> {
        Ok(self.jobs.read().unwrap().values().cloned().collect())
    }

    async fn update_status(&self, id: &JobId, status: JobStatus) -> Result<(), JobStoreError> {
        let mut jobs = self.jobs.write().unwrap();
        match jobs.get_mut(id) {
            Some(j) => {
                j.spec.status = status;
                Ok(())
            }
            None => Err(JobStoreError::NotFound(id.clone())),
        }
    }

    async fn update_next_run(
        &self,
        id: &JobId,
        next_run: Option<String>,
    ) -> Result<(), JobStoreError> {
        let mut jobs = self.jobs.write().unwrap();
        match jobs.get_mut(id) {
            Some(j) => {
                j.spec.next_run = next_run;
                Ok(())
            }
            None => Err(JobStoreError::NotFound(id.clone())),
        }
    }

    async fn record_run(&self, id: &JobId, result: &JobResult) -> Result<(), JobStoreError> {
        self.record_run_at(id, result, self.current_time()).await
    }

    async fn record_run_at(
        &self,
        id: &JobId,
        result: &JobResult,
        now: DateTime<Utc>,
    ) -> Result<(), JobStoreError> {
        let mut jobs = self.jobs.write().unwrap();
        match jobs.get_mut(id) {
            Some(j) => {
                j.last_run = Some(format_ist_iso(now));
                j.last_result = Some(result.clone());
                Ok(())
            }
            None => Err(JobStoreError::NotFound(id.clone())),
        }
    }

    async fn increment_runs(&self, id: &JobId) -> Result<u64, JobStoreError> {
        let mut jobs = self.jobs.write().unwrap();
        match jobs.get_mut(id) {
            Some(j) => {
                j.runs += 1;
                Ok(j.runs)
            }
            None => Err(JobStoreError::NotFound(id.clone())),
        }
    }
}

/// Format a caller-supplied timestamp as RFC3339 IST (zero wall-clock reads).
pub(crate) fn format_ist_iso(now: DateTime<Utc>) -> String {
    IST.timestamp_opt(now.timestamp(), 0)
        .single()
        .expect("valid IST")
        .to_rfc3339()
}
