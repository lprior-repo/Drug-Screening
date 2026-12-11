use std::{fs, path::PathBuf};

use screener::policy;
use tempfile::TempDir;

#[test]
fn documented_defaults_remain_exact_decimal_values() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policy.toml");
    let (policy, _) = policy::load(&path).expect("policy");
    assert!(policy.validate_filter4().is_ok());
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

#[test]
fn filter4_and_sec_spacing_boundaries_fail_closed() {
    let original =
        fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("policy.toml"));
    assert!(original.is_ok(), "policy.toml must be readable");
    let Ok(original) = original else {
        return;
    };
    let temp = TempDir::new();
    assert!(temp.is_ok(), "tempdir must be created");
    let Ok(temp) = temp else {
        return;
    };

    let low_sec_spacing = original.replace("sec_spacing_ms = 105", "sec_spacing_ms = 104");
    assert_ne!(low_sec_spacing, original);
    let sec_path = temp.path().join("sec-spacing.toml");
    assert!(fs::write(&sec_path, low_sec_spacing).is_ok());
    assert!(policy::load(&sec_path).is_err());

    for (needle, replacement) in [
        ("value_shock = \"0.25\"", "value_shock = \"0.20\""),
        ("pe_max = \"15\"", "pe_max = \"16\""),
        ("min_fcf_yield = \"0.06\"", "min_fcf_yield = \"0.05\""),
        (
            "precheck_fraction = \"0.333333\"",
            "precheck_fraction = \"0.5\"",
        ),
        ("tier_a = \"0.66\"", "tier_a = \"0.70\""),
    ] {
        let mutated = original.replace(needle, replacement);
        assert_ne!(
            mutated, original,
            "replacement must mutate policy: {needle}"
        );
        let path = temp.path().join("f4-bad.toml");
        assert!(fs::write(&path, mutated).is_ok());
        let loaded = policy::load(&path);
        assert!(
            loaded.is_ok(),
            "policy::load should parse {needle} before validate_filter4"
        );
        if let Ok((loaded_policy, _)) = loaded {
            assert!(
                loaded_policy.validate_filter4().is_err(),
                "validate_filter4 must reject {replacement}"
            );
        }
    }
}
