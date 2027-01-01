use hft_app::ai_provider::Explanation;
use std::time::{Duration, Instant};
use zeroize::Zeroize;

#[derive(Default)]
pub(crate) struct AiExplanationState {
    pub(crate) topic: String,
    pub(crate) facts_json: String,
    pub(crate) explanation: Option<Explanation>,
    pub(crate) error: Option<&'static str>,
    pending: Option<(u64, Instant)>,
}

impl AiExplanationState {
    pub(crate) fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn begin(&mut self, id: u64, now: Instant) {
        self.pending = Some((id, now));
        self.explanation = None;
        self.error = None;
    }

    pub(crate) fn complete(&mut self, id: u64, result: Result<Explanation, &'static str>) {
        if self.pending.is_some_and(|(pending_id, _)| pending_id == id) {
            self.pending = None;
            match result {
                Ok(explanation) => self.explanation = Some(explanation),
                Err(error) => self.error = Some(error),
            }
        }
    }

    pub(crate) fn expire(&mut self, now: Instant, timeout: Duration) {
        if let Some((id, sent_at)) = self.pending {
            if now.saturating_duration_since(sent_at) >= timeout {
                self.complete(id, Err("Explanation timed out. Retry."));
            }
        }
    }

    pub(crate) fn clear(&mut self) {
        self.topic.zeroize();
        self.facts_json.zeroize();
        if let Some(mut exp) = self.explanation.take() {
            exp.provider_id.zeroize();
            exp.summary.zeroize();
            exp.cited_fields.iter_mut().for_each(|s| s.zeroize());
            exp.caveats.iter_mut().for_each(|s| s.zeroize());
            if let Some(reason) = exp.fallback_reason.as_deref_mut() {
                reason.zeroize();
            }
        }
        self.error = None;
        self.pending = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hft_app::ai_provider::{ProviderTier, AI_PROVIDER_SCHEMA_VERSION};

    fn explanation(summary: &str) -> Explanation {
        Explanation {
            schema_version: AI_PROVIDER_SCHEMA_VERSION,
            provider_tier: ProviderTier::Tier0Template,
            provider_id: "test-tier0".into(),
            summary: summary.into(),
            cited_fields: vec![],
            caveats: vec![],
            simulation_only: true,
            authorizes_live_trading: false,
            mutates_oms_or_risk: false,
            fallback_used: false,
            fallback_reason: None,
        }
    }

    #[test]
    fn matching_error_releases_request_and_preserves_inputs_for_retry() {
        let mut state = AiExplanationState {
            topic: "paper exposure".into(),
            facts_json: r#"{"orders":4}"#.into(),
            ..Default::default()
        };
        let now = Instant::now();
        state.begin(4, now);
        state.complete(3, Err("stale error"));
        assert!(state.is_pending());
        assert_eq!(state.error, None);

        state.complete(4, Err("request unavailable"));
        assert!(!state.is_pending());
        assert_eq!(state.error, Some("request unavailable"));
        assert_eq!(state.topic, "paper exposure");
        assert_eq!(state.facts_json, r#"{"orders":4}"#);

        state.begin(5, now);
        state.complete(4, Err("late error"));
        state.complete(5, Ok(explanation("current reply")));
        assert!(!state.is_pending());
        assert_eq!(state.error, None);
        assert_eq!(state.explanation.unwrap().summary, "current reply");
    }

    #[test]
    fn timeout_boundary_rejects_late_explanation_and_allows_retry() {
        let mut state = AiExplanationState::default();
        let sent = Instant::now();
        let timeout = Duration::from_secs(10);
        state.begin(1, sent);
        state.expire(sent + timeout - Duration::from_millis(1), timeout);
        assert!(state.is_pending());
        state.expire(sent + timeout, timeout);
        assert!(!state.is_pending());
        assert_eq!(state.error, Some("Explanation timed out. Retry."));

        state.begin(2, sent + timeout);
        state.complete(1, Ok(explanation("late reply")));
        assert!(state.is_pending());
        assert!(state.explanation.is_none());
    }

    #[test]
    fn session_reset_clears_private_fields_and_rejects_previous_session_replies() {
        let mut state = AiExplanationState {
            topic: "old session topic".into(),
            facts_json: r#"{"synthetic_pnl":12}"#.into(),
            ..Default::default()
        };
        let now = Instant::now();
        state.begin(8, now);
        state.complete(8, Ok(explanation("old result")));
        state.clear();
        assert!(state.topic.is_empty());
        assert!(state.facts_json.is_empty());
        assert!(state.explanation.is_none());
        assert_eq!(state.error, None);

        state.begin(9, now);
        state.clear();
        assert!(!state.is_pending());
        state.complete(9, Ok(explanation("invalidated request")));
        assert!(state.explanation.is_none());
        state.begin(10, now);
        state.complete(9, Err("previous session error"));
        state.complete(9, Ok(explanation("previous session reply")));
        assert!(state.is_pending());
        assert!(state.explanation.is_none());
        assert_eq!(state.error, None);
    }
}
