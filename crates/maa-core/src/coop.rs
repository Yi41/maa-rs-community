//! Minimal CoopGrant: a short-lived, human-GUI-issued permission for a bound non-human actor
//! (`ai` / `automation`) to perform a bounded number of direct device actions while the human
//! GUI lease remains active. Any human takeover/rotation/release/revoke/kill-switch clears it.

use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, Duration, Utc};
use maa_types::error::{MaaCode, MaaError};
use maa_types::policy::CoopGrant;
use serde_json::json;

pub const COOP_DEFAULT_TTL_SECONDS: u64 = 300;
pub const COOP_MAX_TTL_SECONDS: u64 = 1_800;
pub const COOP_DEFAULT_MAX_ACTIONS: u64 = 1;
pub const COOP_MAX_ACTIONS: u64 = 1_000;
pub const COOP_ALLOWED_CAPS: &[&str] = &["input:tap", "input:swipe"];

static NEXT_COOP_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub struct CoopStore {
    grant: Option<CoopGrant>,
}

#[derive(Debug, Clone)]
pub struct CoopCheckError {
    pub code: &'static str,
    pub message: String,
}

impl CoopCheckError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn parse_expiry(grant: &CoopGrant) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(&grant.expires_at)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

impl CoopStore {
    pub fn create(
        &mut self,
        grantee: &str,
        allowed_caps: Vec<String>,
        max_actions: Option<u64>,
        ttl_seconds: Option<u64>,
        lease_epoch: u64,
        now: DateTime<Utc>,
    ) -> Result<CoopGrant, MaaError> {
        let grantee = grantee.trim();
        if !matches!(grantee, "ai" | "automation") {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "coop grant grantee must be `ai` or `automation`",
            )
            .context(json!({"reason_code": "invalid_coop_grant"})));
        }
        let mut caps: Vec<String> = allowed_caps
            .into_iter()
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty())
            .collect();
        caps.sort();
        caps.dedup();
        if caps.is_empty() {
            caps = COOP_ALLOWED_CAPS.iter().map(|s| (*s).to_string()).collect();
        }
        if caps
            .iter()
            .any(|c| !COOP_ALLOWED_CAPS.contains(&c.as_str()))
        {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                "coop grant allowed_caps may only contain input:tap / input:swipe",
            )
            .context(json!({"reason_code": "invalid_coop_grant"})));
        }
        let max_actions = max_actions.unwrap_or(COOP_DEFAULT_MAX_ACTIONS);
        if !(1..=COOP_MAX_ACTIONS).contains(&max_actions) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("coop grant max_actions must be 1..={COOP_MAX_ACTIONS}"),
            )
            .context(json!({"reason_code": "invalid_coop_grant"})));
        }
        let ttl_seconds = ttl_seconds.unwrap_or(COOP_DEFAULT_TTL_SECONDS);
        if !(1..=COOP_MAX_TTL_SECONDS).contains(&ttl_seconds) {
            return Err(MaaError::new(
                MaaCode::InvalidParams,
                format!("coop grant ttl_seconds must be 1..={COOP_MAX_TTL_SECONDS}"),
            )
            .context(json!({"reason_code": "invalid_coop_grant"})));
        }
        let seq = NEXT_COOP_ID.fetch_add(1, Ordering::SeqCst);
        let grant = CoopGrant {
            grant_id: format!(
                "coop-{}-{seq}",
                now.timestamp_nanos_opt().unwrap_or_default()
            ),
            grantee: grantee.to_string(),
            allowed_caps: caps,
            max_actions,
            used_actions: 0,
            remaining: max_actions,
            ttl_seconds,
            created_at: now.to_rfc3339(),
            expires_at: (now + Duration::seconds(ttl_seconds as i64)).to_rfc3339(),
            lease_epoch,
            revoked: false,
        };
        self.grant = Some(grant.clone());
        Ok(grant)
    }

    fn expire_if_needed(&mut self, now: DateTime<Utc>) {
        let expired = self
            .grant
            .as_ref()
            .and_then(parse_expiry)
            .is_some_and(|exp| exp <= now);
        if expired {
            if let Some(g) = self.grant.as_mut() {
                g.revoked = true;
            }
            self.grant = None;
        }
    }

    /// Active (non-expired, non-revoked) grant status, if any.
    pub fn status(&mut self, now: DateTime<Utc>) -> Option<CoopGrant> {
        self.expire_if_needed(now);
        self.grant.clone().filter(|g| !g.revoked && g.remaining > 0)
    }

    pub fn clear(&mut self) {
        if let Some(g) = self.grant.as_mut() {
            g.revoked = true;
        }
        self.grant = None;
    }

    pub fn revoke(&mut self) -> Option<CoopGrant> {
        let previous = self.grant.clone();
        if let Some(g) = self.grant.as_mut() {
            g.revoked = true;
        }
        previous
    }

    /// Validate a coop proof for a direct write. `grant_id` must match the active grant, the
    /// grantee must match, the capability must be allowed, lease epoch must still match, and
    /// the TTL / action budget must still be valid.
    pub fn validate(
        &mut self,
        grant_id: &str,
        grantee: &str,
        capability: &str,
        lease_epoch: u64,
        now: DateTime<Utc>,
    ) -> Result<CoopGrant, CoopCheckError> {
        self.expire_if_needed(now);
        let Some(grant) = self.grant.as_ref() else {
            return Err(CoopCheckError::new(
                "coop_grant_expired_or_missing",
                "no active coop grant (missing, revoked, or expired)",
            ));
        };
        if grant.revoked || grant.grant_id != grant_id {
            return Err(CoopCheckError::new(
                "coop_grant_revoked",
                "coop grant was revoked or does not match",
            ));
        }
        if grant.lease_epoch != lease_epoch {
            return Err(CoopCheckError::new(
                "coop_grant_stale_epoch",
                "coop grant is bound to a rotated lease epoch",
            ));
        }
        if grant.grantee != grantee {
            return Err(CoopCheckError::new(
                "coop_grant_grantee_mismatch",
                "coop grant is bound to a different grantee",
            ));
        }
        if !grant.allowed_caps.iter().any(|c| c == capability) {
            return Err(CoopCheckError::new(
                "coop_grant_capability_denied",
                format!("capability `{capability}` is not allowed by the coop grant"),
            ));
        }
        if grant.remaining == 0 || grant.used_actions >= grant.max_actions {
            return Err(CoopCheckError::new(
                "coop_grant_exhausted",
                "coop grant action budget is exhausted",
            ));
        }
        Ok(grant.clone())
    }

    pub fn consume(&mut self, grant_id: &str, now: DateTime<Utc>) -> Option<CoopGrant> {
        self.expire_if_needed(now);
        let grant = self.grant.as_mut()?;
        if grant.revoked || grant.grant_id != grant_id || grant.remaining == 0 {
            return None;
        }
        grant.used_actions = grant.used_actions.saturating_add(1);
        grant.remaining = grant.max_actions.saturating_sub(grant.used_actions);
        let out = grant.clone();
        if out.remaining == 0 {
            self.grant = None;
        }
        Some(out)
    }
}
