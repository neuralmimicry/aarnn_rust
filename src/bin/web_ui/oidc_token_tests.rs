// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

//! Which sign-in tokens the web UI accepts, sent through the real routes.

use super::*;
use crate::test_tokens::{self as tokens, AUDIENCE, ISSUER, set, set_time};

/// A gateway in OIDC mode that already holds the issuer's public keys.
async fn gateway(token_endpoint: &str) -> TestGateway {
    let metadata: CoreProviderMetadata = serde_json::from_value(json!({
        "issuer": ISSUER,
        "authorization_endpoint": format!("{ISSUER}/authorize"),
        "token_endpoint": token_endpoint,
        "jwks_uri": format!("{ISSUER}/keys"),
        "response_types_supported": ["code"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256", "RS256", "HS256", "none"],
    }))
    .unwrap();
    let keys = serde_json::from_value(tokens::public_keys()).unwrap();
    let client = CoreClient::from_provider_metadata(
        metadata.set_jwks(keys),
        ClientId::new(AUDIENCE.to_owned()),
        Some(ClientSecret::new("client-secret".to_owned())),
    )
    .set_redirect_uri(
        RedirectUrl::new("https://web.example.com/auth/oidc/callback".into()).unwrap(),
    );
    TestGateway::start(GatewayOptions {
        oidc: Some(client),
        ..Default::default()
    })
    .await
}

fn http() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

/// True for a new session, false for a refusal; anything else fails.
fn signed_in(response: &reqwest::Response, name: &str) -> bool {
    let session = response.headers().contains_key("set-cookie");
    match response.status().as_u16() {
        303 if session => true,
        400 if !session => false,
        status => panic!("{name}: status {status}, session {session}"),
    }
}

#[tokio::test]
async fn exchange_accepts_only_current_tokens_from_the_issuer_for_us() {
    let gateway = gateway("http://127.0.0.1:9/token").await;
    let http = http();
    let exchange = async |name: &str, token: &str| {
        let request = http
            .post(format!("{}/auth/oidc/exchange", gateway.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(format!("id_token={token}"));
        signed_in(&request.send().await.unwrap(), name)
    };

    let only_here: [tokens::Case; 3] = [
        ("audience list with us", false, |c| {
            set(c, "aud", json!(["other", AUDIENCE]))
        }),
        ("no issue time", false, |c| drop(c.remove("iat"))),
        ("just expired", false, |c| set_time(c, "exp", -30)),
    ];
    for (name, accepted, change) in tokens::CLAIM_CASES.into_iter().chain(only_here) {
        let answer = exchange(name, &tokens::token(change)).await;
        assert_eq!(answer, accepted, "{name}");
    }
    for (name, token) in tokens::unproven_tokens() {
        assert!(!exchange(name, &token).await, "{name}");
    }
    assert!(exchange("RS256", tokens::RS256_TOKEN).await);

    let users = gateway.state.users.read().await;
    let subjects: Vec<_> = users.users.iter().map(|user| &user.oidc_subject).collect();
    assert_eq!(subjects, [&Some("alice".to_owned())]);
}

#[tokio::test]
async fn callback_accepts_only_the_token_of_this_sign_in() {
    // The provider's token endpoint answers with the token set here.
    let answer = Arc::new(StdMutex::new(String::new()));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/token", listener.local_addr().unwrap());
    let id_token = answer.clone();
    let provider = Router::new().route(
        "/token",
        post(move || async move {
            let id_token = id_token.lock().unwrap().clone();
            Json(json!({"access_token": "a", "token_type": "Bearer", "id_token": id_token}))
        }),
    );
    let provider = tokio::spawn(async move { axum::serve(listener, provider).await });

    let gateway = gateway(&endpoint).await;
    let pending = &gateway.state.auth.oidc.as_ref().unwrap().pending;
    let http = http();
    let url = format!("{}/auth/oidc/callback?code=c&state=s1", gateway.base);
    let callback = async |name: &str, token: String| {
        *answer.lock().unwrap() = token;
        let sign_in = OidcPendingRecord {
            nonce: "n1".to_owned(),
            pkce_verifier: "v".repeat(43),
        };
        pending.put("s1", &sign_in).await.unwrap();
        signed_in(&http.get(&url).send().await.unwrap(), name)
    };

    let nonce_cases: [tokens::Case; 2] = [
        ("no nonce", false, |c| drop(c.remove("nonce"))),
        ("other nonce", false, |c| set(c, "nonce", json!("n2"))),
    ];
    for (name, accepted, change) in tokens::CLAIM_CASES.into_iter().chain(nonce_cases) {
        let token = tokens::token(|c| {
            set(c, "nonce", json!("n1"));
            change(c);
        });
        assert_eq!(callback(name, token).await, accepted, "{name}");
    }

    let again = http.get(&url).send().await.unwrap();
    assert!(!signed_in(&again, "used state"));
    provider.abort();
}
