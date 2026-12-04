use super::client_auth::ClientAuthenticator;
use crate::credentials::{CredentialStore, SecretString, WindowsCredentialStore};
use sha2::{Digest, Sha256};

const CLIENTS: [&str; 1] = ["antigravity"];

fn store(client: &str, field: &str) -> WindowsCredentialStore {
    let id = format!("gemini-{client}-{field}");
    #[cfg(test)]
    let id = format!("test-{}-{id}", std::process::id());
    WindowsCredentialStore::for_credential_id(id)
        .expect("fixed credential target")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinct_client_scopes_and_revocation() {
        let auth = ClientAuthenticator::generated().unwrap();
        let pair = store("antigravity", "pair");
        let endpoint = store("antigravity", "endpoint");
        let nonce = SecretString::new(crate::security::random_hex(32).unwrap()).unwrap();
        pair.save_runtime_api_key(&nonce).unwrap();
        publish(&auth, 12345);
        let saved = endpoint.read_runtime_api_key().unwrap().unwrap();
        let token = saved.expose_secret().strip_prefix("12345 ").unwrap();
        let header = format!("Bearer {token}");
        let prefix = session_prefix(&auth, Some(&header)).unwrap();
        assert!(prefix.starts_with("lb-antigravity-"));
        assert!(!auth.authenticate(Some(&header)));
        assert!(session_prefix(&ClientAuthenticator::generated().unwrap(), Some(&header)).is_none());
        pair.delete_runtime_api_key().unwrap();
        assert!(session_prefix(&auth, Some(&header)).is_none());
        endpoint.delete_runtime_api_key().unwrap();
    }
}

fn paired_token(auth: &ClientAuthenticator, client: &str) -> Option<String> {
    let nonce = store(client, "pair").read_runtime_api_key().ok()??;
    let master = auth.bearer_copy()?;
    let mut hash = Sha256::new();
    hash.update(b"localbridge-gemini-v1/");
    hash.update(master.expose_secret().as_bytes());
    hash.update(client.as_bytes());
    hash.update(nonce.expose_secret().as_bytes());
    Some(format!("lb-{client}-{:x}", hash.finalize()))
}

pub(super) fn publish(auth: &ClientAuthenticator, port: u16) {
    for client in CLIENTS {
        if let Some(token) = paired_token(auth, client) {
            if let Ok(endpoint) = SecretString::new(format!("{port} {token}")) {
                let vault = store(client, "endpoint");
                let current = vault.read_runtime_api_key().ok().flatten();
                if current.as_ref().map(SecretString::expose_secret) != Some(endpoint.expose_secret()) {
                    let _ = vault.save_runtime_api_key(&endpoint);
                }
            }
        }
    }
}

pub(super) fn session_prefix(auth: &ClientAuthenticator, header: Option<&str>) -> Option<String> {
    let token = header?.strip_prefix("Bearer ")?;
    for client in CLIENTS {
        if token.starts_with(&format!("lb-{client}-")) {
            let expected = paired_token(auth, client)?;
            if super::client_auth::constant_time_eq(token, &expected) {
                return Some(format!("lb-{client}-{:x}-", Sha256::digest(token.as_bytes())));
            }
        }
    }
    None
}
