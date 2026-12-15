//! Bearer-token authentication for the `/mcp` endpoint.
//!
//! Each client (Open WebUI, Hermes, each opencode user) gets its own token so
//! tokens can be revoked one at a time and audit records name the caller.

use std::{path::Path, sync::Arc};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use subtle::ConstantTimeEq;

/// Shortest token accepted at startup; shorter secrets are guessable.
const MIN_TOKEN_LEN: usize = 32;

pub fn is_client_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// Name of the authenticated client, inserted into request extensions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity(pub Arc<str>);

pub struct TokenStore {
    entries: Vec<(ClientIdentity, Vec<u8>)>,
}

impl TokenStore {
    /// Parses `name:token` lines. Blank lines and `#` comments are ignored.
    pub fn parse(text: &str) -> Result<Self> {
        let mut entries: Vec<(ClientIdentity, Vec<u8>)> = Vec::new();
        for (lineno, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let lineno = lineno + 1;
            let Some((name, token)) = line.split_once(':') else {
                bail!("line {lineno}: expected name:token");
            };
            let (name, token) = (name.trim(), token.trim());
            ensure!(
                is_client_name(name),
                "line {lineno}: client name must be [A-Za-z0-9._-]+"
            );
            ensure!(
                token.len() >= MIN_TOKEN_LEN,
                "line {lineno}: token for {name} is shorter than {MIN_TOKEN_LEN} characters"
            );
            ensure!(
                entries.iter().all(|(id, _)| &*id.0 != name),
                "line {lineno}: duplicate client name {name}"
            );
            ensure!(
                entries
                    .iter()
                    .all(|(_, t)| t.as_slice() != token.as_bytes()),
                "line {lineno}: token for {name} is reused by another client"
            );
            entries.push((ClientIdentity(name.into()), token.as_bytes().to_vec()));
        }
        ensure!(!entries.is_empty(), "no client tokens configured");
        Ok(Self { entries })
    }

    pub fn from_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading client tokens {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns the client owning `presented`. Every entry is compared so the
    /// time taken does not reveal which client (if any) matched.
    pub fn verify(&self, presented: &[u8]) -> Option<ClientIdentity> {
        let mut found = None;
        for (id, token) in &self.entries {
            if bool::from(token.as_slice().ct_eq(presented)) {
                found = Some(id.clone());
            }
        }
        found
    }
}

/// Axum middleware: rejects requests without a valid `Authorization: Bearer` token.
pub async fn require_bearer(
    State(store): State<Arc<TokenStore>>,
    mut request: Request,
    next: Next,
) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);

    match presented.and_then(|t| store.verify(t.as_bytes())) {
        Some(identity) => {
            request.extensions_mut().insert(identity);
            next.run(request).await
        }
        None => {
            tracing::warn!(target: "audit", event = "auth_rejected", "missing or invalid bearer token");
            let mut response =
                (StatusCode::UNAUTHORIZED, "invalid or missing bearer token").into_response();
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T1: &str = "openwebui-0123456789abcdef0123456789abcdef";
    const T2: &str = "hermes-0123456789abcdef0123456789abcdef00";

    #[test]
    fn parses_and_verifies() {
        let store =
            TokenStore::parse(&format!("# comment\nopenwebui:{T1}\n\nhermes: {T2}\n")).unwrap();
        assert_eq!(store.len(), 2);
        assert_eq!(store.verify(T1.as_bytes()).unwrap().0.as_ref(), "openwebui");
        assert_eq!(store.verify(T2.as_bytes()).unwrap().0.as_ref(), "hermes");
        assert!(store.verify(b"nope").is_none());
        assert!(store.verify(b"").is_none());
    }

    #[test]
    fn rejects_short_duplicate_and_empty() {
        assert!(TokenStore::parse("a:short").is_err());
        assert!(TokenStore::parse(&format!("a:{T1}\na:{T2}")).is_err());
        assert!(TokenStore::parse(&format!("a:{T1}\nb:{T1}")).is_err());
        assert!(TokenStore::parse("# nothing\n").is_err());
        assert!(TokenStore::parse(&format!("bad name:{T1}")).is_err());
    }
}
