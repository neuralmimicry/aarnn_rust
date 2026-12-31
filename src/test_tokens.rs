// SPDX-FileCopyrightText: masterkiga
// SPDX-License-Identifier: MIT
//
// Licensed under the MIT License. See LICENSE in the project root.

//! Sign-in tokens for tests: good ones, and ones a verifier must refuse.
//!
//! The management API and the web viewer check tokens with different
//! libraries, so both include this file and run the same cases.

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, get_current_timestamp};
use serde_json::{Map, Value, json};

pub const ISSUER: &str = "https://issuer.example.com";
pub const AUDIENCE: &str = "aarnn";

pub type Claims = Map<String, Value>;
/// Name, whether a verifier accepts the token, and the change to good claims.
pub type Case = (&'static str, bool, fn(&mut Claims));

/// Key `k1` is the public half of `signing_key(7)`. Key `k2` signed
/// `RS256_TOKEN`; its private half was thrown away.
const PUBLIC_KEYS: &str = r#"{"keys":[
{"kty":"EC","use":"sig","alg":"ES256","kid":"k1","crv":"P-256","x":"HhhTL9R1TALzBB2cdc6zO4P_2BrHzk_ogsyxyYvFiW4","y":"pGwxHE4v9A3ZajZT5uRURdMt_khuztdcepDGoYiBwKM"},
{"kty":"RSA","use":"sig","alg":"RS256","kid":"k2","e":"AQAB","n":"x1_68ZsL2jxDEjL7isvmaoXHHX19KKB9kFPEnNhqWv0xn5GRkVbDhnmaZyLybTU0t7BoFZM70YBIXvrKS0MUlC9dwUDCKlcCo9cEdZT__PK9l1ZpmL1oEB1gfqAu0Tb9TeAb6ju28dHEztNEEtYl7rCp0_R6by1aX775YcYPmlN0KHFb1iw_B1nSpUT5xQNSVKlOp3KVYGoY2N1ccwU8g3cAL4wu3PbZOZswIJ6d5G-TUoapIAHW2sroxcGDNgyLsopI9Tsk5XcBOb_FuZXdCtC9Ys0GoQEVOOjC4z4K2DO9-i3iEes7poyIBeIer7roEAlzj_fiSOBVEvevnRqErQ"}
]}"#;

/// Key `k1` as an uncompressed point, in base64.
const PUBLIC_POINT: &str =
    "BB4YUy/UdUwC8wQdnHXOszuD/9gax85P6ILMscmLxYlupGwxHE4v9A3ZajZT5uRURdMt/khuztdcepDGoYiBwKM=";

/// Good claims for `alice`, valid until the year 2100, signed by another
/// implementation of RS256.
pub const RS256_TOKEN: &str = "eyJhbGciOiJSUzI1NiIsImtpZCI6ImsyIn0.eyJpc3MiOiJodHRwczovL2lzc3Vlci5leGFtcGxlLmNvbSIsInN1YiI6ImFsaWNlIiwiYXVkIjoiYWFybm4iLCJpYXQiOjE3NjcyMjU2MDAsImV4cCI6NDEwMjQ0NDgwMH0.e6IgZpCU3QBPYDWHvfOnh1LDpowSUFGIeYUUvVwFIKzKjm2rcI4FOhVpox5s5874jQQarbKUmckPyonrHdaqdWbLrfRJcVUrM3BLKK9c5nqvW6fIfDvy7hluifIh0SxV3mUdHOZJt-ONNcq-SzVV-43ui2ZYAPUkT3hNGrX8--66IzdWkCXQJtA8_jnSB_1SlX4ux9vjKrtPkwIrocFx1qyYc8oaOe71goxJSS-SfamU5UweAs7269NYm4_XeFYn3uuKt8tycxVMheY3moGTnPoZgoeqFQI-Z8Ff9H_jpaHZorSb9H38fJeaMz5RqWA7yKkNcecnCLODSkOl2OK4QQ";

/// The issuer's published keys.
pub fn public_keys() -> Value {
    serde_json::from_str(PUBLIC_KEYS).unwrap()
}

/// A P-256 key made from one repeated byte, in PKCS #8 form.
fn signing_key(byte: u8) -> EncodingKey {
    let mut der = vec![
        0x30, 0x41, 0x02, 0x01, 0x00, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02,
        0x01, 0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x04, 0x27, 0x30, 0x25,
        0x02, 0x01, 0x01, 0x04, 0x20,
    ];
    der.extend([byte; 32]);
    EncodingKey::from_ec_der(&der)
}

fn signed_token(alg: Algorithm, key: &EncodingKey, change: impl FnOnce(&mut Claims)) -> String {
    let now = get_current_timestamp();
    let mut claims = Claims::new();
    set(&mut claims, "iss", json!(ISSUER));
    set(&mut claims, "sub", json!("alice"));
    set(&mut claims, "aud", json!(AUDIENCE));
    set(&mut claims, "iat", json!(now));
    set(&mut claims, "exp", json!(now + 600));
    change(&mut claims);
    let mut header = Header::new(alg);
    header.kid = Some("k1".to_owned());
    encode(&header, &claims, key).unwrap()
}

/// A token from the issuer with good claims, after `change`.
pub fn token(change: impl FnOnce(&mut Claims)) -> String {
    signed_token(Algorithm::ES256, &signing_key(7), change)
}

pub fn set(claims: &mut Claims, name: &str, value: Value) {
    claims.insert(name.to_owned(), value);
}

/// Sets a time claim to `seconds` from now.
pub fn set_time(claims: &mut Claims, name: &str, seconds: i64) {
    let time = get_current_timestamp().checked_add_signed(seconds).unwrap();
    set(claims, name, json!(time));
}

/// Both verifiers answer these cases alike.
pub const CLAIM_CASES: [Case; 20] = [
    ("good claims", true, |_| {}),
    ("audience list of one", true, |c| {
        set(c, "aud", json!([AUDIENCE]))
    }),
    ("no issuer", false, |c| drop(c.remove("iss"))),
    ("other issuer", false, |c| {
        set(c, "iss", json!("https://other.example.com"))
    }),
    ("issuer is no text", false, |c| set(c, "iss", json!(1))),
    ("no subject", false, |c| drop(c.remove("sub"))),
    ("subject is no text", false, |c| set(c, "sub", json!(1))),
    ("no audience", false, |c| drop(c.remove("aud"))),
    ("other audience", false, |c| set(c, "aud", json!("other"))),
    ("audience list without us", false, |c| {
        set(c, "aud", json!(["a", "b"]))
    }),
    ("empty audience list", false, |c| set(c, "aud", json!([]))),
    ("no expiry", false, |c| drop(c.remove("exp"))),
    ("expired", false, |c| set_time(c, "exp", -120)),
    ("expiry is no number", false, |c| {
        set(c, "exp", json!("later"))
    }),
    ("start time is zero", true, |c| set(c, "nbf", json!(0))),
    ("started", true, |c| set_time(c, "nbf", -120)),
    // Within the 60 seconds allowed for clock differences.
    ("starts in a moment", true, |c| set_time(c, "nbf", 30)),
    ("starts later", false, |c| set_time(c, "nbf", 300)),
    ("start time is no number", false, |c| {
        set(c, "nbf", json!("later"))
    }),
    ("start time is null", false, |c| set(c, "nbf", Value::Null)),
];

/// Tokens with good claims whose signature proves nothing.
pub fn unproven_tokens() -> [(&'static str, String); 5] {
    let good = token(|_| {});
    let (header, rest) = good.split_once('.').unwrap();
    let (claims, signature) = rest.split_once('.').unwrap();
    let other = token(|c| set(c, "sub", json!("mallory")));
    let other_claims = other.split('.').nth(1).unwrap();
    // {"alg":"none","kid":"k1"}
    let none = "eyJhbGciOiJub25lIiwia2lkIjoiazEifQ";
    let secret = EncodingKey::from_base64_secret(PUBLIC_POINT).unwrap();
    [
        (
            "wrong key",
            signed_token(Algorithm::ES256, &signing_key(8), |_| {}),
        ),
        ("unsigned", format!("{none}.{claims}.")),
        (
            "unsigned, with a signature",
            format!("{none}.{claims}.{signature}"),
        ),
        (
            "public key as a shared secret",
            signed_token(Algorithm::HS256, &secret, |_| {}),
        ),
        (
            "changed claims",
            format!("{header}.{other_claims}.{signature}"),
        ),
    ]
}
