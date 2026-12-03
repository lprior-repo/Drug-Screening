use std::{fs, path::PathBuf};

use screener::policy;
use tempfile::TempDir;

#[test]
fn documented_defaults_remain_exact_decimal_values() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (policy, _) = policy::load(&path).expect("policy");
    assert_eq!(policy.margin.tier_a.to_string(), "0.66");
    assert_eq!(policy.margin.provisional_cap.to_string(), "0.66");
    assert_eq!(policy.margin.research_band.to_string(), "1.25");
    assert_eq!(policy.data.requested_annual_years, 11);
    assert!(policy.circle_of_competence.is_empty());
}

#[test]
fn policy_typos_and_unbounded_retry_counts_fail_closed() {
    let original =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policy.toml"))
            .expect("policy text");
    let temp = TempDir::new().expect("temp");
    for text in [
        original.replace("max_attempts = 3", "max_attempts = 999999"),
        original.replace("tax_rate =", "txa_rate ="),
    ] {
        let path = temp.path().join("bad.toml");
        fs::write(&path, text).expect("write");
        assert!(policy::load(&path).is_err());
    }
}
