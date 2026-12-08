//! Retry and multi-provider fallback wrappers for [`LlmProvider`].
//!
//! Retries and fallbacks apply only to transient pre-first-token failures
//! (`LlmError::is_retryable`). Once a stream yields its first valid
//! [`ChatStreamEvent`], subsequent mid-stream errors are surfaced directly to
//! the caller so partial tokens are never duplicated or spliced across providers.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::{StreamExt, stream};

use tantra_core::Decision;

use crate::{ChatRequest, EventStream, LlmError, LlmProvider, SamplingFingerprint};

/// Exponential backoff policy for [`RetryingProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Maximum number of retry attempts after the initial call fails.
    pub max_retries: usize,
    /// Initial backoff delay before the first retry (when no `Retry-After` header is present).
    pub base_delay: Duration,
    /// Upper bound on any sleep duration (including server `Retry-After` hints).
    pub max_delay: Duration,
    /// Whether to apply bounded deterministic jitter to exponential backoff delays.
    pub use_jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(5),
            use_jitter: true,
        }
    }
}

impl RetryPolicy {
    /// Create a policy with explicit retry budget and backoff bounds.
    pub fn new(max_retries: usize, base_delay: Duration, max_delay: Duration) -> Self {
        Self {
            max_retries,
            base_delay,
            max_delay,
            use_jitter: true,
        }
    }

    /// Enable or disable backoff jitter.
    pub fn with_jitter(mut self, enabled: bool) -> Self {
        self.use_jitter = enabled;
        self
    }

    /// Compute the delay before retry `attempt` (`0`-indexed) for `err`.
    pub fn delay_for(&self, attempt: usize, err: &LlmError) -> Duration {
        if let Some(hint) = err.retry_after() {
            return hint.min(self.max_delay);
        }
        let shift = attempt.min(16) as u32;
        let factor = 1u32.checked_shl(shift).unwrap_or(u32::MAX);
        let raw = self.base_delay.saturating_mul(factor).min(self.max_delay);
        if !self.use_jitter || raw.is_zero() {
            return raw;
        }
        // Bounded 0..24% deterministic additive jitter capped at `max_delay`.
        let extra_pct = ((attempt as u64).wrapping_mul(37).wrapping_add(13)) % 25;
        let extra_nanos = (raw.as_nanos() as u64).saturating_mul(extra_pct) / 100;
        raw.saturating_add(Duration::from_nanos(extra_nanos))
            .min(self.max_delay)
    }
}

/// [`LlmProvider`] decorator that retries transient failures with backoff.
pub struct RetryingProvider<P> {
    inner: Arc<P>,
    policy: RetryPolicy,
}

impl<P: fmt::Debug> fmt::Debug for RetryingProvider<P> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryingProvider")
            .field("inner", &self.inner)
            .field("policy", &self.policy)
            .finish()
    }
}

impl<P> RetryingProvider<P> {
    /// Wrap an inner provider with the supplied [`RetryPolicy`].
    pub fn new(inner: Arc<P>, policy: RetryPolicy) -> Self {
        Self { inner, policy }
    }

    /// Access the wrapped provider.
    pub fn inner(&self) -> &Arc<P> {
        &self.inner
    }
}

#[async_trait]
impl<P: LlmProvider> LlmProvider for RetryingProvider<P> {
    fn model_name(&self) -> &str {
        self.inner.model_name()
    }

    async fn generate(&self, prompt: &str) -> Result<(String, Decision), LlmError> {
        let mut attempt = 0usize;
        loop {
            match self.inner.generate(prompt).await {
                Ok(out) => return Ok(out),
                Err(err) if err.is_retryable() && attempt < self.policy.max_retries => {
                    let delay = self.policy.delay_for(attempt, &err);
                    tracing::warn!(
                        model = %self.inner.model_name(),
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "retrying generate after transient LLM error"
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<EventStream, LlmError> {
        let mut attempt = 0usize;
        loop {
            match open_stream_checking_first(self.inner.as_ref(), request).await {
                Ok(stream) => return Ok(stream),
                Err(err) if err.is_retryable() && attempt < self.policy.max_retries => {
                    let delay = self.policy.delay_for(attempt, &err);
                    tracing::warn!(
                        model = %self.inner.model_name(),
                        attempt,
                        delay_ms = delay.as_millis() as u64,
                        error = %err,
                        "retrying chat_stream before first token after transient LLM error"
                    );
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    attempt += 1;
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn context_window(&self) -> usize {
        self.inner.context_window()
    }

    fn supports(&self, feature: &str) -> bool {
        self.inner.supports(feature)
    }

    fn sampling_fingerprint(&self) -> Option<SamplingFingerprint> {
        self.inner.sampling_fingerprint()
    }
}

/// Ordered failover chain of [`LlmProvider`] backends.
///
/// Tries each provider in order when the preceding provider fails with a
/// retryable pre-first-token error ([`LlmError::is_retryable`]). Non-retryable
/// errors (auth, capability, invalid arguments, context overflow) fail immediately.
pub struct FallbackProvider {
    providers: Vec<Arc<dyn LlmProvider>>,
}

impl fmt::Debug for FallbackProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let models: Vec<&str> = self.providers.iter().map(|p| p.model_name()).collect();
        f.debug_struct("FallbackProvider")
            .field("models", &models)
            .finish()
    }
}

impl FallbackProvider {
    /// Construct a failover chain from an ordered non-empty list of providers.
    pub fn new(providers: Vec<Arc<dyn LlmProvider>>) -> Result<Self, LlmError> {
        if providers.is_empty() {
            return Err(LlmError::Transport(
                "fallback provider chain cannot be empty".to_string(),
            ));
        }
        Ok(Self { providers })
    }

    /// Construct a two-element failover chain from a primary and fallback provider.
    pub fn from_pair(primary: Arc<dyn LlmProvider>, fallback: Arc<dyn LlmProvider>) -> Self {
        Self {
            providers: vec![primary, fallback],
        }
    }

    /// Ordered provider chain (primary first).
    pub fn providers(&self) -> &[Arc<dyn LlmProvider>] {
        &self.providers
    }
}

#[async_trait]
impl LlmProvider for FallbackProvider {
    fn model_name(&self) -> &str {
        self.providers[0].model_name()
    }

    async fn generate(&self, prompt: &str) -> Result<(String, Decision), LlmError> {
        let mut last_err: Option<LlmError> = None;
        for (idx, provider) in self.providers.iter().enumerate() {
            match provider.generate(prompt).await {
                Ok(out) => return Ok(out),
                Err(err) => {
                    let has_next = idx + 1 < self.providers.len();
                    if !err.is_retryable() || !has_next {
                        return Err(err);
                    }
                    tracing::warn!(
                        model = %provider.model_name(),
                        next_model = %self.providers[idx + 1].model_name(),
                        error = %err,
                        "falling back to next LLM provider for generate"
                    );
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| LlmError::Transport("no providers available".into())))
    }

    async fn chat_stream(&self, request: &ChatRequest) -> Result<EventStream, LlmError> {
        let mut last_err: Option<LlmError> = None;
        for (idx, provider) in self.providers.iter().enumerate() {
            match open_stream_checking_first(provider.as_ref(), request).await {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    let has_next = idx + 1 < self.providers.len();
                    if !err.is_retryable() || !has_next {
                        return Err(err);
                    }
                    tracing::warn!(
                        model = %provider.model_name(),
                        next_model = %self.providers[idx + 1].model_name(),
                        error = %err,
                        "falling back to next LLM provider before first token"
                    );
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| LlmError::Transport("no providers available".into())))
    }

    fn context_window(&self) -> usize {
        self.providers[0].context_window()
    }

    fn supports(&self, feature: &str) -> bool {
        self.providers[0].supports(feature)
    }

    fn sampling_fingerprint(&self) -> Option<SamplingFingerprint> {
        self.providers[0].sampling_fingerprint()
    }
}

/// Open `chat_stream` and inspect the first streamed item so retry/failover can
/// trigger cleanly before any token reaches the caller, while never retrying
/// after the first valid event is observed.
async fn open_stream_checking_first<P: LlmProvider + ?Sized>(
    provider: &P,
    request: &ChatRequest,
) -> Result<EventStream, LlmError> {
    let mut stream = provider.chat_stream(request).await?;
    match stream.next().await {
        Some(Ok(first)) => {
            let chained = stream::once(async move { Ok(first) }).chain(stream);
            Ok(Box::pin(chained))
        }
        Some(Err(err)) => Err(err),
        None => Ok(Box::pin(stream::empty())),
    }
}
