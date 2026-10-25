//! Read-only check against the live slskd: it is reachable, the API key
//! works, and it is logged in to Soulseek (a search would 409 otherwise).
//!
//! Never starts a search: each one spends ban budget.  Fails when slskd is
//! unreachable; on a machine that is not this one, set CODA_SKIP_LIVE=1.

use coda_slskd::SlskdClient;

#[tokio::test]
async fn live_slskd_is_connected() {
    dotenvy::dotenv().ok();
    if std::env::var("CODA_SKIP_LIVE").is_ok_and(|v| v == "1") {
        eprintln!("skipping (CODA_SKIP_LIVE)");
        return;
    }
    let url = std::env::var("CODA_SLSKD_URL").expect("CODA_SLSKD_URL unset");
    let key = std::env::var("CODA_SLSKD_API_KEY").expect("CODA_SLSKD_API_KEY unset");

    let state = SlskdClient::new(url, key).server_state().await.unwrap();

    assert!(
        state.state.contains("Connected"),
        "state = {:?}",
        state.state
    );
    assert!(state.is_logged_in, "state = {:?}", state.state);
}
