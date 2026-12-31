// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

//! Which sign-in tokens the web UI accepts, sent through the real routes.

use super::*;
use crate::test_tokens::{self as tokens, AUDIENCE, ISSUER, set, set_time};

/// A gateway in OIDC mode that already holds the issuer's public keys.
async fn gateway(provider: &str) -> TestGateway {
    let metadata: CoreProviderMetadata = serde_json::from_value(json!({
        "issuer": ISSUER,
        "authorization_endpoint": format!("{ISSUER}/authorize"),
        "token_endpoint": format!("{provider}/token"),
        "userinfo_endpoint": format!("{provider}/userinfo"),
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

/// A provider whose token and userinfo endpoints give the answer set here.
async fn provider() -> (String, Arc<StdMutex<Value>>) {
    let answer = Arc::new(StdMutex::new(Value::Null));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let set_answer = answer.clone();
    let reply = move || std::future::ready(Json(answer.lock().unwrap().clone()));
    let app = Router::new()
        .route("/token", post(reply.clone()))
        .route("/userinfo", get(reply));
    tokio::spawn(async move { axum::serve(listener, app).await });
    (url, set_answer)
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
    let gateway = gateway("http://127.0.0.1:9").await;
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
    let (url, answer) = provider().await;
    let gateway = gateway(&url).await;
    let pending = &gateway.state.auth.oidc.as_ref().unwrap().pending;
    let http = http();
    let url = format!("{}/auth/oidc/callback?code=c&state=s1", gateway.base);
    let callback = async |name: &str, token: String| {
        *answer.lock().unwrap() =
            json!({"access_token": "a", "token_type": "Bearer", "id_token": token});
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
}

#[tokio::test]
async fn exchange_needs_the_id_token_and_uses_userinfo_only_for_the_same_subject() {
    let (url, answer) = provider().await;
    let gateway = gateway(&url).await;
    let http = http();
    let exchange = async |name: &str, body: String| {
        let request = http
            .post(format!("{}/auth/oidc/exchange", gateway.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(body);
        signed_in(&request.send().await.unwrap(), name)
    };
    let accounts = async || {
        let users = gateway.state.users.read().await;
        let account = |user: &UserRecord| (user.oidc_subject.clone(), user.email.clone());
        users.users.iter().map(account).collect::<Vec<_>>()
    };
    let alice = Some("alice".to_owned());

    *answer.lock().unwrap() = json!({"sub": "alice", "email": "alice@example.com"});
    assert!(!exchange("access token only", "access_token=a".to_owned()).await);
    assert!(!exchange("empty ID token", "access_token=a&id_token=".to_owned()).await);
    assert_eq!(accounts().await, []);

    let body = format!("access_token=a&id_token={}", tokens::token(|_| {}));
    *answer.lock().unwrap() = json!({"sub": "mallory", "email": "mallory@example.com"});
    assert!(exchange("userinfo for another subject", body.clone()).await);
    assert_eq!(accounts().await, [(alice.clone(), None)]);

    *answer.lock().unwrap() = json!({"sub": "alice", "email": "alice@example.com"});
    assert!(exchange("userinfo for the same subject", body).await);
    let email = Some("alice@example.com".to_owned());
    assert_eq!(accounts().await, [(alice, email)]);
}
