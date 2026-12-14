use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const CHATGPT_CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";
// Model eligibility is version-gated. Keep the tested default in one place.
pub const DEFAULT_CODEX_CLIENT_VERSION: &str = "0.177.4";
const ISSUER: &str = "https://auth.openai.com";
const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const SCOPE: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";
const DEFAULT_PORTS: [u16; 2] = [1455, 1457];

#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAISsoTokens {
    pub id_token: String,
    pub access_token: String,
    pub refresh_token: String,
    pub account_id: String,
    pub last_refresh: f64,
}

impl std::fmt::Debug for OpenAISsoTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("OpenAISsoTokens { [redacted] }")
    }
}

#[derive(Clone, Debug)]
pub struct OpenAISsoAuthStore {
    pub root: PathBuf,
    pub path: PathBuf,
}

impl OpenAISsoAuthStore {
    pub fn new(root: Option<PathBuf>) -> Self {
        let root = root.unwrap_or_else(crate::memory::default_vegvisir_data_root);
        let path = auth_store_path(&root);
        Self { root, path }
    }

    pub fn from_metadata(metadata: &BTreeMap<String, Value>) -> Self {
        Self::new(
            metadata
                .get("auth_root")
                .and_then(Value::as_str)
                .filter(|root| !root.trim().is_empty())
                .map(PathBuf::from),
        )
    }

    pub fn load(&self) -> anyhow::Result<Option<OpenAISsoTokens>> {
        let bytes = match fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        Ok(Some(OpenAISsoTokens::from_store_json(
            &serde_json::from_slice(&bytes)?,
        )?))
    }

    // Keep the lock on a stable sibling inode. The credential file is atomically replaced.
    fn lock(&self) -> anyhow::Result<fs::File> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(self.root.join("auth"))?;
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(self.path.with_extension("lock"))?;
        file.lock()?;
        Ok(file)
    }

    pub fn save(&self, tokens: &OpenAISsoTokens) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        self.save_locked(tokens)
    }

    fn save_locked(&self, tokens: &OpenAISsoTokens) -> anyhow::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if tokens.access_token.trim().is_empty()
            || tokens.refresh_token.trim().is_empty()
            || tokens.account_id.trim().is_empty()
        {
            anyhow::bail!(
                "Refusing to replace the saved OpenAI SSO session with incomplete credentials."
            );
        }
        let dir = self.root.join("auth");
        let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
        temp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        serde_json::to_writer_pretty(temp.as_file_mut(), &tokens.as_json())?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path)?;
        fs::File::open(dir)?.sync_all()?;
        Ok(())
    }

    pub fn clear(&self) -> anyhow::Result<()> {
        let _lock = self.lock()?;
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn status(&self) -> String {
        match self.load() {
            Ok(Some(tokens)) => {
                let suffix = jwt_exp(&tokens.access_token)
                    .map(|expiry| {
                        let minutes = ((expiry - now_seconds()).max(0.0) as u64) / 60;
                        format!("; access token expires in {minutes} min")
                    })
                    .unwrap_or_default();
                format!(
                    "OpenAI SSO is logged in for account {}{}.",
                    tokens.account_id, suffix
                )
            }
            Err(_) => "OpenAI SSO could not read the saved session. Check file permissions or use /auth openai-sso --force.".to_string(),
            Ok(None) => "OpenAI SSO is not logged in. Run /auth openai-sso.".to_string(),
        }
    }
}

impl OpenAISsoTokens {
    pub fn from_store_json(data: &Value) -> anyhow::Result<Self> {
        let tokens = data
            .get("tokens")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                anyhow::anyhow!("OpenAI SSO auth data is incomplete. Run /auth openai-sso.")
            })?;
        let id_token = tokens
            .get("id_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let access_token = tokens
            .get("access_token")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow::anyhow!("OpenAI SSO auth data is incomplete. Run /auth openai-sso.")
            })?
            .to_string();
        let refresh_token = tokens
            .get("refresh_token")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow::anyhow!("OpenAI SSO auth data is incomplete. Run /auth openai-sso.")
            })?
            .to_string();
        let account_id = tokens
            .get("account_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| jwt_claim(&id_token, "chatgpt_account_id"))
            .ok_or_else(|| {
                anyhow::anyhow!("OpenAI SSO auth data is incomplete. Run /auth openai-sso.")
            })?;
        Ok(Self {
            id_token,
            access_token,
            refresh_token,
            account_id,
            last_refresh: data
                .get("last_refresh")
                .and_then(Value::as_f64)
                .unwrap_or_else(now_seconds),
        })
    }

    pub fn as_json(&self) -> Value {
        serde_json::json!({
            "provider": "openai-sso",
            "issuer": ISSUER,
            "tokens": {
                "id_token": self.id_token,
                "access_token": self.access_token,
                "refresh_token": self.refresh_token,
                "account_id": self.account_id,
            },
            "last_refresh": self.last_refresh,
        })
    }
}

pub fn load_fresh_tokens() -> anyhow::Result<OpenAISsoTokens> {
    load_fresh_tokens_from_store(OpenAISsoAuthStore::new(None), ISSUER)
}

pub fn login(
    root: Option<PathBuf>,
    open_browser: bool,
    timeout: Duration,
) -> anyhow::Result<String> {
    login_with_issuer(root, open_browser, timeout, ISSUER)
}

pub fn login_with_issuer(
    root: Option<PathBuf>,
    open_browser: bool,
    timeout: Duration,
    issuer: &str,
) -> anyhow::Result<String> {
    let store = OpenAISsoAuthStore::new(root);
    let verifier = token_urlsafe();
    let challenge = code_challenge(&verifier);
    let state = token_urlsafe();
    let (listener, redirect_uri) = bind_callback_listener()?;
    let auth_url = authorize_url(issuer, &redirect_uri, &challenge, &state);
    if open_browser {
        open_url(&auth_url);
    }
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + timeout;
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    anyhow::bail!(
                        "OpenAI SSO login timed out. Open this URL manually:\n{auth_url}"
                    );
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error.into()),
        }
    };
    let request = read_http_request(&mut stream)?;
    let (code, callback_state) = parse_callback_request(&request)?;
    if callback_state != state {
        write_http_response(
            &mut stream,
            400,
            "Vegvisir OpenAI SSO login failed. You can close this tab.",
        )?;
        anyhow::bail!("OpenAI SSO callback state did not match.");
    }
    let tokens = exchange_code_with_issuer(&code, &redirect_uri, &verifier, issuer)?;
    store.save(&tokens)?;
    write_http_response(
        &mut stream,
        200,
        "Vegvisir OpenAI SSO login complete. You can close this tab.",
    )?;
    Ok(format!(
        "OpenAI SSO login complete for account {}.",
        tokens.account_id
    ))
}

pub fn exchange_code(
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> anyhow::Result<OpenAISsoTokens> {
    exchange_code_with_issuer(code, redirect_uri, verifier, ISSUER)
}

pub fn exchange_code_with_issuer(
    code: &str,
    redirect_uri: &str,
    verifier: &str,
    issuer: &str,
) -> anyhow::Result<OpenAISsoTokens> {
    let url = format!("{}/oauth/token", issuer.trim_end_matches('/'));
    let data: Value = ureq::post(&url)
        .timeout(Duration::from_secs(30))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", CLIENT_ID),
            ("code_verifier", verifier),
        ])
        .map_err(|error| match error {
            ureq::Error::Status(code, response) => {
                let needs_login = response.into_json::<Value>().ok()
                    .is_some_and(|body| body["error"] == "invalid_grant");
                if needs_login {
                    anyhow::anyhow!("OpenAI SSO grant is no longer valid. Run /auth openai-sso --force.")
                } else {
                    anyhow::anyhow!("OpenAI SSO token request failed (HTTP {code}). Saved credentials were left in place.")
                }
            }
            other => anyhow::anyhow!("OpenAI SSO token request failed: {other}"),
        })?
        .into_json()?;
    let id_token = data
        .get("id_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let access_token = data
        .get("access_token")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("OpenAI SSO token response omitted access_token."))?
        .to_string();
    let refresh_token = data
        .get("refresh_token")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("OpenAI SSO token response omitted refresh_token."))?
        .to_string();
    let account_id = jwt_claim(&id_token, "chatgpt_account_id")
        .or_else(|| jwt_claim(&access_token, "chatgpt_account_id"))
        .ok_or_else(|| anyhow::anyhow!("OpenAI SSO token did not include a ChatGPT account id."))?;
    Ok(OpenAISsoTokens {
        id_token,
        access_token,
        refresh_token,
        account_id,
        last_refresh: now_seconds(),
    })
}

pub fn load_fresh_tokens_for_metadata(
    metadata: &BTreeMap<String, Value>,
) -> anyhow::Result<OpenAISsoTokens> {
    load_fresh_tokens_from_store(OpenAISsoAuthStore::from_metadata(metadata), ISSUER)
}

pub fn load_fresh_tokens_from_store(
    store: OpenAISsoAuthStore,
    issuer: &str,
) -> anyhow::Result<OpenAISsoTokens> {
    let Some(tokens) = store.load()? else {
        anyhow::bail!("OpenAI SSO is not logged in. Run /auth openai-sso.");
    };
    if jwt_exp(&tokens.access_token)
        .map(|expiry| expiry < now_seconds() + 120.0)
        .unwrap_or(false)
    {
        refresh(tokens, &store, issuer)
    } else {
        Ok(tokens)
    }
}

pub fn refresh(
    tokens: OpenAISsoTokens,
    store: &OpenAISsoAuthStore,
    issuer: &str,
) -> anyhow::Result<OpenAISsoTokens> {
    // A TUI, desktop bridge, and child processes can all notice expiry together.
    // Re-read after acquiring the lock so only one spends the rotating refresh token.
    let _lock = store.lock()?;
    let Some(current) = store.load()? else {
        anyhow::bail!("OpenAI SSO is logged out. Run /auth openai-sso.");
    };
    if current.account_id != tokens.account_id {
        anyhow::bail!("OpenAI SSO account changed during refresh. Retry the request.");
    }
    if current.refresh_token != tokens.refresh_token || current.access_token != tokens.access_token
    {
        return Ok(current);
    }
    let url = format!("{}/oauth/token", issuer.trim_end_matches('/'));
    let data: Value = ureq::post(&url)
        .timeout(Duration::from_secs(30))
        .set("Content-Type", "application/x-www-form-urlencoded")
        .send_form(&[
            ("client_id", CLIENT_ID),
            ("grant_type", "refresh_token"),
            ("refresh_token", &tokens.refresh_token),
        ])
        .map_err(|error| match error {
            ureq::Error::Status(code, response) => {
                let needs_login = response.into_json::<Value>().ok()
                    .is_some_and(|body| body["error"] == "invalid_grant");
                if needs_login {
                    anyhow::anyhow!("OpenAI SSO grant is no longer valid. Run /auth openai-sso --force.")
                } else {
                    anyhow::anyhow!("OpenAI SSO token request failed (HTTP {code}). Saved credentials were left in place.")
                }
            }
            other => anyhow::anyhow!("OpenAI SSO token request failed: {other}"),
        })?
        .into_json()?;
    let refreshed = OpenAISsoTokens {
        id_token: data
            .get("id_token")
            .and_then(Value::as_str)
            .unwrap_or(&tokens.id_token)
            .to_string(),
        access_token: data
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| anyhow::anyhow!("OpenAI SSO refresh omitted access_token."))?
            .to_string(),
        refresh_token: data
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(&tokens.refresh_token)
            .to_string(),
        account_id: tokens.account_id,
        last_refresh: now_seconds(),
    };
    store.save_locked(&refreshed)?;
    Ok(refreshed)
}

pub fn codex_base_url(metadata: &BTreeMap<String, Value>) -> String {
    metadata
        .get("codex_base_url")
        .and_then(Value::as_str)
        .unwrap_or(CHATGPT_CODEX_BASE_URL)
        .trim_end_matches('/')
        .to_string()
}

/// Returns the Codex catalog protocol version expected by the ChatGPT model endpoint.
pub fn codex_client_version(metadata: &BTreeMap<String, Value>) -> String {
    metadata
        .get("codex_client_version")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|version| !version.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let version = std::env::var("VEGVISIR_CODEX_CLIENT_VERSION").ok()?;
            let version = version.trim();
            let mut parts = version.split('.');
            ((0..3).all(|_| parts.next().is_some_and(|p| p.parse::<u32>().is_ok()))
                && parts.next().is_none())
            .then(|| version.to_owned())
        })
        .unwrap_or_else(|| DEFAULT_CODEX_CLIENT_VERSION.to_owned())
}

pub fn auth_store_available() -> bool {
    OpenAISsoAuthStore::new(None)
        .load()
        .ok()
        .flatten()
        .is_some()
}

fn jwt_claim(token: &str, key: &str) -> Option<String> {
    let claims = jwt_claims(token);
    claims
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            claims
                .get("https://api.openai.com/auth")
                .and_then(Value::as_object)
                .and_then(|nested| nested.get(key))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn jwt_exp(token: &str) -> Option<f64> {
    jwt_claims(token).get("exp").and_then(Value::as_f64)
}

fn jwt_claims(token: &str) -> Value {
    let Some(payload) = token.split('.').nth(1) else {
        return Value::Object(Default::default());
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload.as_bytes()) else {
        return Value::Object(Default::default());
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|_| Value::Object(Default::default()))
}

fn bind_callback_listener() -> anyhow::Result<(TcpListener, String)> {
    for port in DEFAULT_PORTS {
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            return Ok((listener, format!("http://localhost:{port}/auth/callback")));
        }
    }
    anyhow::bail!("Could not start local OpenAI SSO callback server on ports 1455 or 1457.")
}

fn authorize_url(issuer: &str, redirect_uri: &str, challenge: &str, state: &str) -> String {
    let params = [
        ("response_type", "code"),
        ("client_id", CLIENT_ID),
        ("redirect_uri", redirect_uri),
        ("scope", SCOPE),
        ("code_challenge", challenge),
        ("code_challenge_method", "S256"),
        ("id_token_add_organizations", "true"),
        ("codex_cli_simplified_flow", "true"),
        ("state", state),
        ("originator", "vegvisir"),
    ];
    let query = params
        .into_iter()
        .map(|(key, value)| format!("{key}={}", urlencoding::encode(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{}/oauth/authorize?{query}", issuer.trim_end_matches('/'))
}

fn token_urlsafe() -> String {
    URL_SAFE_NO_PAD.encode(UuidBytes::new())
}

struct UuidBytes([u8; 32]);

impl UuidBytes {
    fn new() -> Self {
        let first = uuid::Uuid::new_v4();
        let second = uuid::Uuid::new_v4();
        let mut bytes = [0_u8; 32];
        bytes[..16].copy_from_slice(first.as_bytes());
        bytes[16..].copy_from_slice(second.as_bytes());
        Self(bytes)
    }
}

impl AsRef<[u8]> for UuidBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

fn code_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn open_url(url: &str) {
    #[cfg(target_os = "macos")]
    let candidates = ["open"];
    #[cfg(not(target_os = "macos"))]
    let candidates = ["xdg-open", "sensible-browser"];
    for command in candidates {
        if Command::new(command).arg(url).spawn().is_ok() {
            break;
        }
    }
}

fn read_http_request(stream: &mut impl Read) -> anyhow::Result<String> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let n = stream.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..n]);
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

fn parse_callback_request(request: &str) -> anyhow::Result<(String, String)> {
    let request_line = request
        .lines()
        .next()
        .ok_or_else(|| anyhow::anyhow!("OpenAI SSO callback request was empty."))?;
    let path = request_line
        .split_whitespace()
        .nth(1)
        .ok_or_else(|| anyhow::anyhow!("OpenAI SSO callback request was malformed."))?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    if path != "/auth/callback" {
        anyhow::bail!("OpenAI SSO callback path was not /auth/callback.");
    }
    let mut code = None;
    let mut state = None;
    let mut error = None;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = urlencoding::decode(key)?.into_owned();
        let value = urlencoding::decode(value)?.into_owned();
        match key.as_str() {
            "code" => code = Some(value),
            "state" => state = Some(value),
            "error" | "error_description" => error = Some(value),
            _ => {}
        }
    }
    if let Some(error) = error {
        anyhow::bail!("{error}");
    }
    Ok((
        code.ok_or_else(|| anyhow::anyhow!("OpenAI SSO callback omitted code."))?,
        state.ok_or_else(|| anyhow::anyhow!("OpenAI SSO callback omitted state."))?,
    ))
}

fn write_http_response(stream: &mut impl Write, status: u16, message: &str) -> anyhow::Result<()> {
    let reason = if status == 200 { "OK" } else { "Bad Request" };
    let body = format!("<html><body><p>{message}</p></body></html>");
    write!(
        stream,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    )?;
    Ok(())
}

fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn auth_store_path(root: impl AsRef<Path>) -> PathBuf {
    root.as_ref().join("auth").join("openai_sso.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};

    fn expired() -> OpenAISsoTokens {
        OpenAISsoTokens {
            access_token: format!("example.{}.test", URL_SAFE_NO_PAD.encode(br#"{"exp":1}"#)),
            refresh_token: "synthetic-refresh".into(),
            account_id: "synthetic-account".into(),
            id_token: String::new(),
            last_refresh: 1.0,
        }
    }

    #[test]
    fn debug_output_omits_credentials_and_account() {
        assert_eq!(format!("{:?}", expired()), "OpenAISsoTokens { [redacted] }");
    }

    #[test]
    fn simultaneous_refresh_rotates_once_and_survives_reopen() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = OpenAISsoAuthStore::new(Some(tmp.path().into()));
        store.save(&expired())?;
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let barrier = Arc::new(Barrier::new(3));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let (store, issuer, barrier) = (store.clone(), issuer.clone(), barrier.clone());
            workers.push(thread::spawn(move || {
                let stale = store.load().unwrap().unwrap();
                barrier.wait();
                refresh(stale, &store, &issuer)
            }));
        }
        barrier.wait();
        let request = server.recv_timeout(Duration::from_secs(5))?.unwrap();
        assert_eq!(request.url(), "/oauth/token");
        request.respond(tiny_http::Response::from_string(
            r#"{"access_token":"new-access","refresh_token":"rotated"}"#,
        ))?;
        for worker in workers {
            assert_eq!(worker.join().unwrap()?.refresh_token, "rotated");
        }
        assert!(server.try_recv()?.is_none());
        assert_eq!(store.path.metadata()?.permissions().mode() & 0o777, 0o600);
        let reopened = OpenAISsoAuthStore::new(Some(tmp.path().into()));
        assert_eq!(
            load_fresh_tokens_from_store(reopened, &issuer)?.access_token,
            "new-access"
        );
        assert!(server.try_recv()?.is_none());
        Ok(())
    }

    #[test]
    fn failed_refresh_preserves_credentials_and_logout_wins_over_stale_worker() -> anyhow::Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let store = OpenAISsoAuthStore::new(Some(tmp.path().into()));
        store.save(&expired())?;
        let original = fs::read(&store.path)?;
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", server.server_addr());
        let responder = thread::spawn(move || {
            let req = server
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            req.respond(tiny_http::Response::from_string(
                r#"{"refresh_token":"incomplete"}"#,
            ))
            .unwrap();
        });
        assert!(load_fresh_tokens_from_store(store.clone(), &issuer).is_err());
        responder.join().unwrap();
        assert_eq!(fs::read(&store.path)?, original);
        store.clear()?;
        assert!(refresh(expired(), &store, &issuer).is_err());
        assert!(store.load()?.is_none());
        Ok(())
    }
}
