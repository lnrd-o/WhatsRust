//! Talks to the real server with a sign-in that is never linked to anyone.
//! Run with `cargo test -p whatsrust-engine --test relink -- --ignored`.

use std::time::Duration;

use whatsrust_engine::{Command, Engine, Update, start};

/// A batch of codes lasts under three minutes; a new batch must follow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the network and about three minutes"]
async fn expired_codes_are_replaced() {
    let folder = std::env::temp_dir().join(format!("whatsrust-expiry-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut engine = start(&folder).await.unwrap();
    let expiring = async {
        let started = std::time::Instant::now();
        loop {
            let update = engine.updates.recv().await.expect("the engine should keep running");
            // Only the kind: a code is a sign-in secret.
            let kind = format!("{update:?}");
            println!("{:?} {}", started.elapsed(), kind.split([' ', '{', '(']).next().unwrap());
            if matches!(update, Update::LinkCodesExpired) {
                break;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(240), expiring).await.expect("codes never expired");
    next_code(&mut engine).await;
    drop(engine);
    let _ = std::fs::remove_dir_all(&folder);
}

async fn next_code(engine: &mut Engine) -> (String, bool) {
    let mut logged_out = false;
    let waiting = async {
        loop {
            match engine.updates.recv().await.expect("the engine should keep running") {
                Update::LinkCode { code, .. } => return (code, logged_out),
                Update::LoggedOut => logged_out = true,
                Update::Stopped(reason) => panic!("stopped: {reason}"),
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(40), waiting).await.expect("no code arrived in time")
}

/// Everything after the first comma identifies this sign-in's keys.
fn keys(code: &str) -> &str {
    code.split_once(',').expect("a code has several parts").1
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs the network"]
async fn unlinking_brings_up_a_new_code() {
    let folder = std::env::temp_dir().join(format!("whatsrust-relink-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let mut engine = start(&folder).await.unwrap();
    let (first, logged_out) = next_code(&mut engine).await;
    assert!(!logged_out);

    engine.commands.send(Command::Logout).unwrap();
    let (second, logged_out) = next_code(&mut engine).await;
    assert!(logged_out);
    assert_ne!(keys(&first), keys(&second), "the new code must use new keys");

    drop(engine);
    let _ = std::fs::remove_dir_all(&folder);
}
