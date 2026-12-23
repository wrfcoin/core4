//! The quote client against defi-node's contract (defi-protocols `crates/defi-node/src/routes.rs`):
//! POST /api/defi/pools/{id}/quote with integer text, answered in the simulator envelope.

use mockito::{Matcher, Server, ServerGuard};
use serde_json::{json, Value};
use wrfcoin_cli::defi_quote::{DefiQuoteClient, QuoteDirection, DEFI_URL_ENV};
use wrfcoin_cli::errors::{CliError, CliErrorCode};

/// One more than a JavaScript number or an f64 can hold.
const BIG: u128 = 9_007_199_254_740_993;

fn envelope() -> Value {
    json!({"simulated": true, "custodial": false, "settlement": "none", "pool_id": 1,
           "amount_in": BIG.to_string(), "amount_out": "9007199254740995", "direction": "b_to_a"})
}

async fn ask(status: usize, body: Value) -> (anyhow::Result<wrfcoin_cli::defi_quote::FixtureQuote>, ServerGuard) {
    let mut server = Server::new_async().await;
    let route = server
        .mock("POST", "/api/defi/pools/1/quote")
        .match_body(Matcher::Json(json!({"amount_in": "9007199254740993", "direction": "b_to_a"})))
        .with_status(status)
        .with_header("content-type", "application/json")
        .with_body(body.to_string())
        .expect(1)
        .create_async()
        .await;
    let result = DefiQuoteClient::new(&format!("{}/", server.url())).unwrap().quote(1, QuoteDirection::BToA, BIG).await;
    route.assert_async().await;
    (result, server)
}

fn code(err: &anyhow::Error) -> CliErrorCode {
    err.downcast_ref::<CliError>().expect("typed error").code()
}

#[tokio::test]
async fn amounts_a_float_cannot_hold_arrive_and_return_unchanged() {
    let (quote, _server) = ask(200, envelope()).await;
    let quote = quote.unwrap();
    assert_eq!((quote.pool_id, quote.amount_in, quote.amount_out), (1, BIG, 9_007_199_254_740_995));
}

#[tokio::test]
async fn an_answer_that_is_not_the_simulated_quote_asked_for_is_refused() {
    for (field, value) in [
        ("simulated", json!(false)),
        ("custodial", json!(true)),
        ("settlement", json!("on-chain")),
        ("pool_id", json!(2)),
        ("direction", json!("a_to_b")),
        ("amount_in", json!("9007199254740992")),
        ("amount_out", json!(1.5)),
        ("amount_out", json!("1.5")),
        ("amount_out", json!("+1")),
        ("amount_out", json!("-1")),
    ] {
        let mut body = envelope();
        body[field] = value.clone();
        let (result, _server) = ask(200, body).await;
        assert!(result.is_err(), "{field} = {value}");
    }
    for field in ["simulated", "custodial", "settlement"] {
        let mut body = envelope();
        body.as_object_mut().unwrap().remove(field);
        assert!(ask(200, body).await.0.is_err(), "without {field}");
    }
}

#[tokio::test]
async fn a_refusal_keeps_the_service_reason() {
    for (status, expected) in [(404, CliErrorCode::NotFound), (400, CliErrorCode::ValidationError)] {
        let refusal = json!({"simulated": true, "custodial": false, "settlement": "none", "unavailable": true, "reason": "unknown pool 1"});
        let err = ask(status, refusal).await.0.unwrap_err();
        assert_eq!(code(&err), expected);
        assert!(err.to_string().contains("unknown pool 1"), "{err}");
    }
}

#[test]
fn without_an_address_quotes_are_unavailable() {
    std::env::remove_var(DEFI_URL_ENV);
    for client in [DefiQuoteClient::from_env(), DefiQuoteClient::new("  ")] {
        let err = client.err().expect("no default address");
        assert_eq!(code(&err), CliErrorCode::NotFound);
        assert!(err.to_string().contains("unavailable") && err.to_string().contains(DEFI_URL_ENV), "{err}");
    }
}

#[tokio::test]
async fn an_address_that_carries_a_secret_is_refused_and_no_error_shows_the_address() {
    // Put together here, so that no text in this file looks like a real login.
    let (user, word) = (["sample", "user"].join("-"), ["sample", "word"].join("-"));
    let host = "127.0.0.1:1";
    for address in [
        format!("http://{user}:{word}@{host}"),
        format!("http://{user}@{host}"),
        format!("http://{host}/?key={word}"),
        format!("http://{host}/#{word}"),
        format!("{user}:{word}@host"),
    ] {
        let err = DefiQuoteClient::new(&address).err().expect("refused");
        assert_eq!(code(&err), CliErrorCode::ConfigError);
        let text = format!("{err:?}");
        assert!(text.contains(DEFI_URL_ENV) && !text.contains("sample-"), "{text}");
    }
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let client = DefiQuoteClient::new(&format!("http://127.0.0.1:{port}/inner")).unwrap();
    let err = client.quote(1, QuoteDirection::AToB, 5).await.unwrap_err();
    assert_eq!(code(&err), CliErrorCode::ConnectionError);
    assert!(!format!("{err:?}").contains("/inner"), "{err:?}");
}
