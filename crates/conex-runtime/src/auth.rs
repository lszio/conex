use std::collections::HashSet;
use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};

use conex_proto::{ConexError, Grant};
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Signs, verifies, and revokes scoped `Grant` tokens using HMAC-SHA256.
pub struct GrantAuthority {
    secret: Vec<u8>,
    revoked: RwLock<HashSet<String>>,
}

impl GrantAuthority {
    pub fn new(secret: impl Into<Vec<u8>>) -> Self {
        Self {
            secret: secret.into(),
            revoked: RwLock::new(HashSet::new()),
        }
    }

    pub fn issue(&self, grant: &Grant) -> Result<String, ConexError> {
        let payload = serde_json::to_vec(grant)
            .map_err(|e| ConexError::internal(format!("encode grant: {e}")))?;
        let sig = self.sign(&payload)?;
        Ok(format!("{}.{}", hex::encode(payload), hex::encode(sig)))
    }

    pub fn verify(&self, token: &str) -> Result<Grant, ConexError> {
        let (payload_hex, sig_hex) = token
            .split_once('.')
            .ok_or_else(|| ConexError::unauthorized("malformed grant token"))?;
        let payload = hex::decode(payload_hex)
            .map_err(|_| ConexError::unauthorized("invalid grant payload encoding"))?;
        let provided_sig = hex::decode(sig_hex)
            .map_err(|_| ConexError::unauthorized("invalid grant signature encoding"))?;

        let mut mac = HmacSha256::new_from_slice(&self.secret)
            .map_err(|_| ConexError::internal("invalid signing key"))?;
        mac.update(&payload);
        mac.verify_slice(&provided_sig)
            .map_err(|_| ConexError::unauthorized("invalid grant signature"))?;

        let grant: Grant = serde_json::from_slice(&payload)
            .map_err(|_| ConexError::unauthorized("corrupt grant payload"))?;

        if self
            .revoked
            .read()
            .expect("revoked lock")
            .contains(&grant.grant_id)
        {
            return Err(ConexError::unauthorized("grant has been revoked"));
        }

        let now = now_unix_secs();
        if grant.expires_at <= now {
            return Err(ConexError::unauthorized("grant has expired"));
        }

        Ok(grant)
    }

    pub fn revoke(&self, grant_id: impl Into<String>) {
        self.revoked
            .write()
            .expect("revoked lock")
            .insert(grant_id.into());
    }

    pub fn authorize_capability(
        &self,
        grant: &Grant,
        node_id: &str,
        capability: &str,
        is_relayed: bool,
    ) -> Result<(), ConexError> {
        if is_relayed && !grant.allow_relay {
            return Err(ConexError::forbidden("grant does not permit hub relay"));
        }
        if let Some(target) = &grant.node_id
            && target != node_id
        {
            return Err(ConexError::forbidden("grant is restricted to another node"));
        }
        let matched = grant
            .scopes
            .iter()
            .any(|pattern| scope_matches(pattern, capability));
        if !matched {
            return Err(ConexError::forbidden(format!(
                "grant does not cover capability '{capability}'"
            )));
        }
        Ok(())
    }

    fn sign(&self, payload: &[u8]) -> Result<Vec<u8>, ConexError> {
        let mut mac = HmacSha256::new_from_slice(&self.secret)
            .map_err(|_| ConexError::internal("invalid signing key"))?;
        mac.update(payload);
        Ok(mac.finalize().into_bytes().to_vec())
    }
}

pub fn scope_matches(pattern: &str, capability: &str) -> bool {
    if pattern == "*" || pattern == capability {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix("/*") {
        return capability
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'));
    }
    false
}

pub fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use conex_proto::{Principal, PrincipalKind};

    #[test]
    fn issue_verify_and_revoke_grant() {
        let auth = GrantAuthority::new(b"test-secret-key");
        let grant = Grant {
            grant_id: "g-1".into(),
            subject: Principal {
                id: "owner".into(),
                kind: PrincipalKind::User,
            },
            scopes: vec!["llm/*".into(), "metrics/snapshot".into()],
            node_id: Some("node-home".into()),
            allow_relay: true,
            expires_at: now_unix_secs() + 60,
        };
        let token = auth.issue(&grant).unwrap();
        let verified = auth.verify(&token).unwrap();
        assert_eq!(verified.grant_id, "g-1");

        auth.authorize_capability(&verified, "node-home", "llm/chat", true)
            .unwrap();
        assert!(
            auth.authorize_capability(&verified, "node-home", "agent/run", true)
                .is_err()
        );
        assert!(
            auth.authorize_capability(&verified, "other-node", "llm/chat", true)
                .is_err()
        );

        auth.revoke("g-1");
        assert!(auth.verify(&token).is_err());
    }
}
