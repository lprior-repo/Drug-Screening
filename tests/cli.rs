use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use screener::{
    model::{Observation, SnapshotMode},
    store::Store,
};
use tempfile::TempDir;

fn project() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn command(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_screener"))
        .current_dir(project())
        .arg("--store")
        .arg(root)
        .args(args)
        .env_remove("FMP_API_KEY")
        .env_remove("FRED_API_KEY")
        .env_remove("SEC_USER_AGENT")
        .env("HTTP_PROXY", "http://127.0.0.1:9")
        .env("HTTPS_PROXY", "http://127.0.0.1:9")
        .env("ALL_PROXY", "http://127.0.0.1:9")
        .output()
        .expect("execute screener")
}

fn seed(root: &Path) -> String {
    let output = command(
        root,
        &[
            "refresh",
            "--fixture",
            "fixtures/synthetic",
            "--as-of",
            "2026-12-03",
            "--captured-at",
            "2026-12-03T00:00:00Z",
        ],
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).expect("UTF-8 output");
    assert!(stdout.lines().count() <= 60, "summary exceeds contract");
    assert!(stdout.contains("SYNTHETIC FIXTURE"));
    stdout
        .lines()
        .next()
        .expect("snapshot receipt")
        .strip_prefix("Snapshot ")
        .expect("snapshot prefix")
        .to_owned()
}

#[test]
fn fixture_to_published_snapshot_to_byte_identical_offline_replay() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("store");
    let id = seed(&root);
    assert_eq!(
        seed(&root),
        id,
        "same exact refresh inputs must be idempotent"
    );
    let a = temp.path().join("a.json");
    let b = temp.path().join("b.json");
    for path in [&a, &b] {
        let output = command(
            &root,
            &[
                "replay",
                "--snapshot",
                &id,
                "--output",
                path.to_str().expect("path"),
            ],
        );
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let bytes = fs::read(a).expect("replay A");
    assert_eq!(bytes, fs::read(b).expect("replay B"));
    assert_eq!(screener::model::sha256(&bytes), id);
    assert_eq!(
        Store::open_read_only(&root)
            .expect("store")
            .list(20)
            .expect("list"),
        vec![id]
    );
}

#[test]
fn dual_class_zero_missing_and_full_explanation_remain_distinct() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("store");
    let id = seed(&root);
    let snapshot = Store::open_read_only(&root)
        .expect("store")
        .verify(&id)
        .expect("verified");
    assert_eq!(snapshot.mode, SnapshotMode::Fixture);
    assert_eq!(snapshot.securities.len(), 4);
    assert_eq!(snapshot.issuers.len(), 3);
    let class_a = snapshot
        .securities
        .iter()
        .find(|s| s.ticker == "SYN.A")
        .expect("class A");
    let class_b = snapshot
        .securities
        .iter()
        .find(|s| s.ticker == "SYN.B")
        .expect("class B");
    assert_eq!(class_a.issuer_id, class_b.issuer_id);
    assert_ne!(class_a.price.amount(), class_b.price.amount());
    assert!(snapshot.issuers.iter().flat_map(|issuer| &issuer.annuals).flat_map(|annual| annual.fields.values())
        .any(|observation| matches!(observation, Observation::Value { amount, .. } if amount.is_zero())));
    assert!(
        snapshot
            .issuers
            .iter()
            .flat_map(|issuer| &issuer.annuals)
            .flat_map(|annual| annual.fields.values())
            .any(|observation| matches!(observation, Observation::Missing { .. }))
    );
    let output = command(&root, &["explain", "--snapshot", &id, "--ticker", "SHORT"]);
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("UTF-8");
    assert!(stdout.lines().count() <= 80);
    assert!(stdout.contains("No value, price trigger, investment status"));
}

#[test]
fn invalid_inputs_never_create_a_store_or_overwrite_an_export() {
    let temp = TempDir::new().expect("temp");
    let nonexistent = temp.path().join("missing");
    let output = command(&nonexistent, &["coverage", "--snapshot", "../escape"]);
    assert!(!output.status.success());
    assert!(!nonexistent.exists(), "read-only command created a store");
    let root = temp.path().join("valid");
    let id = seed(&root);
    let output_path = temp.path().join("protected.json");
    fs::write(&output_path, "keep existing bytes").expect("write existing");
    let output = command(
        &root,
        &[
            "export",
            "--snapshot",
            &id,
            "--output",
            output_path.to_str().expect("path"),
        ],
    );
    assert!(!output.status.success());
    assert_eq!(
        fs::read_to_string(output_path).expect("read"),
        "keep existing bytes"
    );
}

#[test]
fn tampered_payload_is_rejected_by_replay_and_coverage() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("store");
    let id = seed(&root);
    let snapshot = Store::open_read_only(&root)
        .expect("store")
        .verify(&id)
        .expect("verified");
    let payload = snapshot.payloads.first().expect("raw reference");
    let object_path = root.join("payloads").join(&payload.hash);
    fs::remove_file(&object_path).expect("replace test payload");
    fs::write(object_path, b"tampered").expect("corrupt payload");
    let output = command(&root, &["coverage", "--snapshot", &id]);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("integrity"));
}

#[test]
fn unconfigured_live_refresh_archives_failure_without_empty_snapshot() {
    let temp = TempDir::new().expect("temp");
    let root = temp.path().join("store");
    let output = command(
        &root,
        &[
            "refresh",
            "--as-of",
            "2026-12-03",
            "--captured-at",
            "2026-12-03T00:00:00Z",
        ],
    );
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("no snapshot published"), "{stderr}");
    assert!(
        Store::open_read_only(&root)
            .expect("store")
            .list(20)
            .expect("list")
            .is_empty()
    );
    assert!(
        fs::read_dir(root.join("failures"))
            .expect("failure archive")
            .next()
            .is_some()
    );
}
