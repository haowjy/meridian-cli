//! WorkOS AuthKit OAuth 2.0 Authorization Code + PKCE loopback login and refresh.
//!
//! Discovers `<server>/.well-known/oauth-protected-resource/mcp` ->
//! `<auth_server>/.well-known/oauth-authorization-server`, runs a local
//! `http://127.0.0.1:<port>/callback` listener, exchanges the code for tokens,
//! and stores them in the OS Keychain.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{Duration, Utc};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};
use url::Url;
use uuid::Uuid;

use crate::keychain::{self, StoredTokens};

#[derive(Debug, Deserialize)]
struct ProtectedResourceMetadata {
    authorization_servers: Vec<String>,
    #[serde(default)]
    resource: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AuthServerMetadata {
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct DynamicClientRegistration {
    client_id: String,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

pub fn generate_pkce_pair() -> (String, String) {
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    let verifier = URL_SAFE_NO_PAD.encode(raw);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub async fn login(home: &Path, server_url: &str) -> Result<StoredTokens> {
    let base = server_url.trim_end_matches('/');
    let http = reqwest::Client::new();

    let prm_url = format!("{base}/.well-known/oauth-protected-resource/mcp");
    let prm: ProtectedResourceMetadata = http
        .get(&prm_url)
        .send()
        .await
        .with_context(|| format!("fetching {prm_url}"))?
        .error_for_status()?
        .json()
        .await?;

    let auth_issuer = prm
        .authorization_servers
        .first()
        .context("protected resource metadata has no authorization_servers")?
        .trim_end_matches('/');

    let asm_url = format!("{auth_issuer}/.well-known/oauth-authorization-server");
    let asm: AuthServerMetadata = http
        .get(&asm_url)
        .send()
        .await
        .with_context(|| format!("fetching {asm_url}"))?
        .error_for_status()?
        .json()
        .await?;

    // Bind ephemeral loopback listener for OAuth redirect.
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let client_id = if let Ok(id) = std::env::var("MERIDIAN_FLOW_OAUTH_CLIENT_ID") {
        id
    } else if let Some(reg_url) = &asm.registration_endpoint {
        let reg: DynamicClientRegistration = http
            .post(reg_url)
            .json(&serde_json::json!({
                "client_name": "Meridian Flow Runner",
                "redirect_uris": [&redirect_uri],
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none"
            }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        reg.client_id
    } else {
        "meridian-flow-cli".into()
    };

    let (verifier, challenge) = generate_pkce_pair();
    let state = Uuid::new_v4().simple().to_string();

    let mut auth_url = Url::parse(&asm.authorization_endpoint)?;
    {
        let mut q = auth_url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &client_id);
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("code_challenge", &challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("state", &state);
        if let Some(res) = &prm.resource {
            q.append_pair("resource", res);
        }
    }

    println!("Open this URL in your browser to sign in to Meridian Flow:\n\n  {auth_url}\n");
    open_browser(auth_url.as_str());

    let code = wait_for_callback(listener, &state).await?;

    let token_resp: TokenResponse = http
        .post(&asm.token_endpoint)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.as_str()),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", verifier.as_str()),
        ])
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    let expires_at = token_resp
        .expires_in
        .map(|secs| Utc::now() + Duration::seconds(secs));
    let tokens = StoredTokens {
        server_url: base.to_owned(),
        access_token: token_resp.access_token,
        refresh_token: token_resp.refresh_token,
        expires_at,
        token_endpoint: Some(asm.token_endpoint),
        client_id: Some(client_id),
    };
    keychain::save_tokens(home, &tokens)?;
    Ok(tokens)
}

/// Returns a usable access token, refreshing it when it is about to expire or when
/// `force_refresh` is set (Flow closed the last connection with `4401`, which it also
/// sends for an access token it considers expired, e.g. under clock skew).
pub async fn ensure_valid_access_token(
    home: &Path,
    dev_token: Option<&str>,
    force_refresh: bool,
) -> Result<String> {
    if let Some(dev) = dev_token {
        return Ok(dev.to_owned());
    }
    if let Ok(env_dev) = std::env::var("MERIDIAN_FLOW_DEV_TOKEN")
        && !env_dev.trim().is_empty()
    {
        return Ok(env_dev);
    }

    let Some(mut tokens) = keychain::load_tokens(home)? else {
        bail!("not logged in; run `meridian-flow login` first (or pass --dev-token)");
    };
    if !force_refresh && !tokens.is_expiring_soon() {
        return Ok(tokens.access_token);
    }

    let (Some(refresh), Some(endpoint)) =
        (tokens.refresh_token.clone(), tokens.token_endpoint.clone())
    else {
        if force_refresh {
            bail!("the saved session cannot be refreshed; run `meridian-flow login` again");
        }
        return Ok(tokens.access_token);
    };

    let mut form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh),
    ];
    if let Some(cid) = &tokens.client_id {
        form.push(("client_id", cid.clone()));
    }

    let http = reqwest::Client::new();
    let refreshed: TokenResponse = http
        .post(&endpoint)
        .form(&form)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;

    tokens.access_token = refreshed.access_token;
    if let Some(rt) = refreshed.refresh_token {
        tokens.refresh_token = Some(rt);
    }
    tokens.expires_at = refreshed
        .expires_in
        .map(|secs| Utc::now() + Duration::seconds(secs));
    keychain::save_tokens(home, &tokens)?;
    Ok(tokens.access_token)
}

async fn wait_for_callback(listener: TcpListener, expected_state: &str) -> Result<String> {
    let (stream, _) = listener.accept().await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).await?;

    let path = request_line
        .split_whitespace()
        .nth(1)
        .context("malformed HTTP callback request")?;
    let parsed = Url::parse(&format!("http://127.0.0.1{path}"))?;
    let mut code = None;
    let mut state = None;
    for (k, v) in parsed.query_pairs() {
        if k == "code" {
            code = Some(v.into_owned());
        } else if k == "state" {
            state = Some(v.into_owned());
        }
    }

    let ok = state.as_deref() == Some(expected_state) && code.is_some();
    let body = if ok {
        "Meridian Flow runner signed in. You may close this tab."
    } else {
        "Sign-in failed (invalid OAuth state or missing code)."
    };
    let response = format!(
        "HTTP/1.1 {} OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        if ok { "200" } else { "400" },
        body.len(),
        body
    );
    let _ = write_half.write_all(response.as_bytes()).await;
    let _ = write_half.flush().await;

    ensure!(
        state.as_deref() == Some(expected_state),
        "OAuth state mismatch"
    );
    code.context("missing OAuth authorization code")
}

fn open_browser(url: &str) {
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(target_os = "linux")]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    #[cfg(windows)]
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", url])
        .spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_pair_is_valid_s256() {
        let (verifier, challenge) = generate_pkce_pair();
        assert!(verifier.len() >= 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        assert_eq!(challenge, expected);
    }
}
