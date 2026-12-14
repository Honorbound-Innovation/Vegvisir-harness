//! Opt-in catalog check. Never initiate interactive login or submit a model prompt.
use vegvisir_rust::{core::ProviderConfig, model_discovery::discover_openai_sso_models};

#[test]
#[ignore = "contacts the live OpenAI catalog using the operator's Vegvisir session"]
fn saved_openai_sso_catalog() {
    // No custom endpoint or workspace metadata in this live check.
    let provider = ProviderConfig {
        name: "openai-sso".into(),
        display_name: None,
        kind: "openai_sso".into(),
        api_key_env: None,
        base_url: None,
        auth_type: "oauth".into(),
        enabled: true,
        metadata: Default::default(),
    };
    match discover_openai_sso_models(&provider) {
        Ok(models) => assert!(!models.is_empty(), "empty model catalog"),
        Err(error) => {
            // Never log a response body, account identifier or credential.
            let message = error.to_string();
            let reason = if message.contains("not logged in") {
                "no saved profile"
            } else if message.contains("grant is no longer valid") {
                "refresh grant rejected"
            } else if message.contains("token request failed") {
                "token refresh failed"
            } else if message.contains("failed: 401") {
                "unauthorized"
            } else if message.contains("failed: 403") {
                "access denied"
            } else {
                "catalog unavailable"
            };
            panic!("OpenAI SSO: {reason}");
        }
    }
}
