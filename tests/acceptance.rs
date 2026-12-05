// Offline CLI acceptance. SCREENER_ACCEPTANCE_BIN selects an exact release binary;
// otherwise Cargo's CARGO_BIN_EXE_screener is used.
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::{
    error::Error,
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

const AS_OF: &str = "2026-12-03";
const CAPTURED: &str = "2026-12-03T00:00:00Z";
const TICKER: &str = "FULL";
const CIK: &str = "0000000002";
const CYCLE: &str = "Synthetic acceptance scenario and invented cycle assessment.";
const OWNER: &str = "Synthetic owner assessment for CLI acceptance only.";
const ANNUAL: &str = "Our company produces imaginary widgets for diversified customers and recurring-demand markets.";
const PROXY: &str = "The Compensation Committee granted named executive officers performance-based RSUs with payouts determined by three-year relative total shareholder return targets.";
const HUMAN: &str = "Our workforce plan supports employee retention through annual engagement reviews and manager follow-up. Role-specific training prepares teams to serve customers and maintain product quality. We monitor vacancies, internal mobility, and completion of required training, then adjust hiring and development programs.";
const DEEP: [&str; 6] = ["deep12", "deep3", "deep4", "deep5", "deep6", "deep7"];
type R<T = ()> = Result<T, Box<dyn Error>>;
fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}
fn bin() -> PathBuf {
    std::env::var_os("SCREENER_ACCEPTANCE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_screener")))
}
fn read(p: &Path) -> R<Value> {
    Ok(serde_json::from_slice(&fs::read(p)?)?)
}
fn write(p: &Path, v: &Value) -> R {
    let mut s = serde_json::to_vec_pretty(v)?;
    s.push(b'\n');
    fs::write(p, s)?;
    Ok(())
}
fn copy(src: &Path, dst: &Path) -> R {
    fs::create_dir_all(dst)?;
    for ent in fs::read_dir(src)? {
        let ent = ent?;
        let to = dst.join(ent.file_name());
        if ent.file_type()?.is_dir() {
            copy(&ent.path(), &to)?
        } else {
            fs::copy(ent.path(), to)?;
        }
    }
    Ok(())
}
fn hash(s: &str) -> R<String> {
    s.split(|c: char| !c.is_ascii_hexdigit())
        .find(|w| w.len() == 64)
        .map(str::to_owned)
        .ok_or_else(|| format!("missing hash in {s}").into())
}
fn run_timeout(mut command: Command) -> R<Output> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let started = Instant::now();
    loop {
        if let Some(_status) = child.try_wait()? {
            return Ok(child.wait_with_output()?);
        }
        if started.elapsed() >= Duration::from_secs(30) {
            child.kill()?;
            let output = child.wait_with_output()?;
            return Err(format!(
                "CLI exceeded the 30 second deadline: {}",
                String::from_utf8_lossy(&output.stderr)
            )
            .into());
        }
        thread::sleep(Duration::from_millis(20));
    }
}
fn fixture(dir: &Path, variant: &str) -> R<PathBuf> {
    let dst = dir.join(variant);
    copy(&root().join("fixtures/synthetic"), &dst)?;
    let comp = dst.join("fmp").join(TICKER);
    let mut prices = read(&comp.join("prices.json"))?;
    let price = match variant {
        "growth_only" => 15.25,
        "split" => 4.5,
        _ => 9.0,
    };
    for f in ["open", "high", "low", "adjClose", "close"] {
        prices[0][f] = json!(price)
    }
    write(&comp.join("prices.json"), &prices)?;
    if variant == "split" {
        write(
            &comp.join("splits.json"),
            &json!([{"symbol":TICKER,"date":"2026-06-01","numerator":2,"denominator":1}]),
        )?;
    }
    let mut balances = read(&comp.join("balance.json"))?;
    if variant == "missing_bridge" {
        balances[0]["cashAndCashEquivalents"] = Value::Null;
        write(&comp.join("balance.json"), &balances)?;
    }
    let income = read(&comp.join("income.json"))?;
    let income = &income[0];
    let balance = &balances[0];
    let sec = dst.join("sec").join(CIK);
    let ah = [
        "Item 1. Business",
        "Item 1A. Risk Factors",
        "Item 7. Management Discussion and Analysis",
        "Item 8. Financial Statements and Supplementary Data",
    ];
    let annual=ah.iter().map(|h|format!("<h2>{h}</h2><p>{}</p>",if h.contains("Risk Factors"){"Our suppliers may fail to deliver components, which could disrupt production, reduce product sales, and lower revenue from customers."}else{ANNUAL})).collect::<Vec<_>>().join("\n");
    let ph = [
        "Executive Compensation",
        "Corporate Governance",
        "Management and Board",
        "Human Capital Matters",
    ];
    let proxy = ph
        .iter()
        .map(|h| {
            format!(
                "<h2>{h}</h2><p>{}</p>",
                if h.contains("Human Capital") {
                    HUMAN
                } else {
                    PROXY
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(
        sec.join("annual.html"),
        format!("<!doctype html><html><body>{annual}</body></html>\n"),
    )?;
    fs::write(
        sec.join("proxy.html"),
        format!("<!doctype html><html><body>{proxy}</body></html>\n"),
    )?;
    let ip = sec.join("submissions.json");
    let mut index = read(&ip)?;
    let recent = &mut index["filings"]["recent"];
    let pi = recent["form"]
        .as_array()
        .and_then(|a| a.iter().position(|x| x == "DEF 14A"))
        .ok_or("proxy row absent")?;
    let mut extra = serde_json::Map::new();
    for (k, v) in recent.as_object().ok_or("recent not object")? {
        extra.insert(k.clone(), v[pi].clone());
    }
    extra.insert("accessionNumber".into(), json!("0000000002-26-000004"));
    extra.insert("primaryDocument".into(), json!("same-day-proxy.htm"));
    for (k, v) in extra {
        recent[k].as_array_mut().ok_or("not array")?.push(v)
    }
    if variant == "non_reliance" {
        for (k, v) in [
            ("accessionNumber", json!("0000000002-26-000003")),
            ("filingDate", json!("2026-06-15")),
            ("reportDate", json!("2026-06-15")),
            ("form", json!("8-K")),
            ("primaryDocument", json!("nonreliance.htm")),
            ("items", json!("4.02")),
        ] {
            recent[k].as_array_mut().ok_or("not array")?.push(v)
        }
    }
    write(&ip, &index)?;
    let mut facts = serde_json::Map::new();
    let fields = [
        (
            "RevenueFromContractWithCustomerExcludingAssessedTax",
            income["revenue"].clone(),
            "USD",
            true,
        ),
        (
            "OperatingIncomeLoss",
            income["operatingIncome"].clone(),
            "USD",
            true,
        ),
        ("NetIncomeLoss", income["netIncome"].clone(), "USD", true),
        (
            "WeightedAverageNumberOfDilutedSharesOutstanding",
            income["weightedAverageShsOutDil"].clone(),
            "shares",
            true,
        ),
        ("LongTermDebtCurrent", json!(0), "USD", false),
        (
            "LongTermDebtNoncurrent",
            balance["totalDebt"].clone(),
            "USD",
            false,
        ),
        ("ShortTermBorrowings", json!(0), "USD", false),
        (
            "LongTermDebtAndFinanceLeaseObligationsCurrent",
            json!(0),
            "USD",
            false,
        ),
        (
            "LongTermDebtAndFinanceLeaseObligationsNoncurrent",
            balance["totalDebt"].clone(),
            "USD",
            false,
        ),
        (
            "CashAndCashEquivalentsAtCarryingValue",
            balance["cashAndCashEquivalents"].clone(),
            "USD",
            false,
        ),
        (
            "ShortTermInvestments",
            balance["shortTermInvestments"].clone(),
            "USD",
            false,
        ),
    ];
    for (name, val, unit, duration) in fields {
        let val = if variant == "mismatch" && name.starts_with("Revenue") {
            json!(160000000)
        } else {
            val
        };
        let mut row = json!({"end":income["date"],"val":val,"accn":"0000000002-26-000001","filed":income["filingDate"],"fy":2025,"fp":"FY","form":"10-K"});
        if duration {
            row["start"] = json!("2025-01-01")
        }
        let mut units = serde_json::Map::new();
        units.insert(unit.to_owned(), json!([row]));
        facts.insert(
            name.into(),
            json!({"label":name,"description":"Invented synthetic data.","units":units}),
        );
    }
    write(
        &sec.join("companyfacts.json"),
        &json!({"cik":2,"entityName":"Synthetic Complete Industrial","facts":{"us-gaap":facts}}),
    )?;
    let mp = dst.join("manifest.json");
    let mut manifest = read(&mp)?;
    let payloads = manifest["payloads"]
        .as_array_mut()
        .ok_or("payloads missing")?;
    payloads
        .retain(|p| !(p["dataset"] == "sec_company_facts" && p["subject"] == format!("cik:{CIK}")));
    payloads.push(json!({"source":"sec","dataset":"sec_company_facts","subject":format!("cik:{CIK}"),"path":format!("sec/{CIK}/companyfacts.json"),"retrieved_at":CAPTURED,"status":200}));
    write(&mp, &manifest)?;
    Ok(dst)
}
struct App {
    bin: PathBuf,
    dir: PathBuf,
    store: PathBuf,
    questions: Value,
    basis: PathBuf,
    cycle_answers: PathBuf,
}
impl App {
    fn new(dir: &Path) -> R<Self> {
        fs::create_dir_all(dir)?;
        let questions: Value = toml::from_str(&fs::read_to_string(root().join("questions.toml"))?)?;
        let qs = questions["questions"]
            .as_array()
            .ok_or("questions missing")?;
        let basis = dir.join("share-basis.json");
        write(
            &basis,
            &json!({"schema_version":1,"securities":[{"ticker":TICKER,"price_basis_date":"2026-12-02","diluted_shares_basis_date":"latest_fiscal_period_end","class_claim_multiplier":"1","reason":"Synthetic closing price and annual count use the fixture conventions."}]}),
        )?;
        let mut ca = serde_json::Map::new();
        for q in qs {
            if q["run_level"] == true && q["answer_required"] != false {
                ca.insert(q["id"].as_str().ok_or("id missing")?.into(), json!(CYCLE));
            }
        }
        let cycle_answers = dir.join("cycle-answers.json");
        write(&cycle_answers, &Value::Object(ca))?;
        let fw = fs::read_to_string(root().join("docs/FRAMEWORK.txt"))?;
        let lines = fw
            .lines()
            .enumerate()
            .filter_map(|(i, l)| (!l.trim().is_empty()).then_some((i + 1, l.trim().to_owned())))
            .collect::<Vec<_>>();
        let registered = qs
            .iter()
            .map(|q| {
                Ok((
                    usize::try_from(q["framework_line"].as_i64().ok_or("line missing")?)?,
                    q["text"].as_str().ok_or("text missing")?.to_owned(),
                ))
            })
            .collect::<R<Vec<_>>>()?;
        assert_eq!(registered, lines, "Framework registry coverage");
        let bin = fs::canonicalize(bin())?;
        Ok(Self {
            bin,
            dir: dir.into(),
            store: dir.join("store"),
            questions: questions["questions"].clone(),
            basis,
            cycle_answers,
        })
    }
    fn cli<I, S>(&self, args: I) -> R<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut c = Command::new("unshare");
        c.args(["-Urn"])
            .arg(&self.bin)
            .arg("--store")
            .arg(&self.store)
            .args(args)
            .current_dir(root())
            .env_remove("FMP_API_KEY")
            .env_remove("FRED_API_KEY")
            .env_remove("SEC_USER_AGENT")
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("xdg"))
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9");
        let o = run_timeout(c)?;
        let out = String::from_utf8(o.stdout)?;
        let err = String::from_utf8(o.stderr)?;
        assert!(o.status.success(), "CLI failed: {out}\n{err}");
        Ok(out)
    }
    fn fail_cli<I, S>(&self, args: I) -> R<Output>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let mut command = Command::new("unshare");
        command
            .args(["-Urn"])
            .arg(&self.bin)
            .arg("--store")
            .arg(&self.store)
            .args(args)
            .current_dir(root())
            .env_remove("FMP_API_KEY")
            .env_remove("FRED_API_KEY")
            .env_remove("SEC_USER_AGENT")
            .env("HOME", &self.dir)
            .env("XDG_CONFIG_HOME", self.dir.join("xdg"))
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("HTTPS_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9");
        run_timeout(command)
    }
    fn refresh(&self, v: &str) -> R<String> {
        let src = fixture(&self.dir, v)?;
        hash(&self.cli([
            "refresh".to_owned(),
            "--fixture".into(),
            src.display().to_string(),
            "--share-basis".into(),
            self.basis.display().to_string(),
            "--as-of".into(),
            AS_OF.into(),
            "--captured-at".into(),
            CAPTURED.into(),
        ])?)
    }
    fn run(&self, s: &str, note: Option<&str>) -> R<String> {
        let mut a = vec!["run".into(), "--snapshot".into(), s.into()];
        if let Some(n) = note {
            a.extend([
                "--cycle-note".into(),
                n.into(),
                "--cycle-answers".into(),
                self.cycle_answers.display().to_string(),
            ])
        }
        let out = self.cli(a)?;
        assert!(out.lines().count() <= 60);
        hash(&out)
    }
    fn replay(&self, r: &str, name: &str) -> R<Vec<u8>> {
        let p = self.dir.join(format!("{name}.json"));
        self.cli(["replay", "--run", r, "--output", p.to_str().ok_or("path")?])?;
        Ok(fs::read(p)?)
    }
    fn company(&self, r: &str, name: &str) -> R<Value> {
        let v: Value = serde_json::from_slice(&self.replay(r, name)?)?;
        assert_eq!(v["companies"].as_array().map(Vec::len), Some(4));
        v["companies"]
            .as_array()
            .and_then(|a| a.iter().find(|x| x["ticker"] == TICKER))
            .cloned()
            .ok_or_else(|| "company absent".into())
    }
    fn owner(&self, s: &str) -> R {
        for q in self.questions.as_array().ok_or("questions")? {
            if q["source"] == "owner" && q["stage"] != "run" && q["answer_required"] != false {
                self.cli([
                    "owner",
                    "--snapshot",
                    s,
                    "--ticker",
                    TICKER,
                    "--question",
                    q["id"].as_str().ok_or("id")?,
                    "--answer",
                    OWNER,
                ])?;
            }
        }
        Ok(())
    }
    fn pack(&self, r: &str, p: &str, label: &str, audit: bool) -> R<Value> {
        let output = self.dir.join(format!("pack-{label}-{p}.json"));
        let mut a = vec![
            "pack".into(),
            "--run".into(),
            r.into(),
            "--ticker".into(),
            TICKER.into(),
            "--part".into(),
            p.into(),
            "--output".into(),
            output.display().to_string(),
        ];
        if audit {
            a.push("--audit".into())
        }
        let txt = self.cli(a)?;
        assert!(!txt.contains(ANNUAL) && !txt.contains(PROXY));
        let v = read(&output)?;
        Ok(v.get("pack").cloned().unwrap_or(v))
    }
    fn question(&self, id: &str) -> R<&Value> {
        self.questions
            .as_array()
            .and_then(|a| a.iter().find(|q| q["id"] == id))
            .ok_or_else(|| "question missing".into())
    }
    fn submit(
        &self,
        r: &str,
        pack: &Value,
        label: &str,
        failure: Option<i64>,
        fabricate: bool,
    ) -> R<String> {
        let qs = pack["questions"].as_array().ok_or("pack questions")?;
        let mut ans = Vec::new();
        let mut verdict = serde_json::Map::new();
        let mut basis = serde_json::Map::new();
        for q in qs {
            let id = q["id"].as_str().ok_or("id")?;
            let reg = self.question(id)?;
            let f = reg["filter"].as_i64().ok_or("filter")?;
            verdict.insert(f.to_string(), json!("pass"));
            let (quote, loc) = citation(pack, q)?;
            ans.push(json!({"question_id":id,"answer":"Entirely synthetic response for CLI acceptance.","assessment":if quote.is_empty(){"unknown"}else{"favorable"},"quote":quote,"location":loc,"confidence":if q["source"]=="web"{"low"}else{"high"}}));
        }
        if let Some(f) = failure {
            let ix = qs
                .iter()
                .position(|q| {
                    self.question(q["id"].as_str().unwrap_or_default())
                        .is_ok_and(|r| r["filter"] == f && r["basis_for_fail"] == true)
                        && q["source"] == "annual_report"
                })
                .ok_or("fail question absent")?;
            assert!(!ans[ix]["quote"].as_str().unwrap_or_default().is_empty());
            ans[ix]["assessment"] = json!("unfavorable");
            if fabricate {
                ans[ix]["quote"] =
                    json!("This invented quote is deliberately absent from the pack.")
            }
            verdict.insert(f.to_string(), json!("fail"));
            basis.insert(f.to_string(), json!([qs[ix]["id"].clone()]));
        }
        let mut flag_answers = serde_json::Map::new();
        for flag in pack["raised_flags"].as_array().into_iter().flatten() {
            let f = flag.as_str().ok_or("flag")?;
            let sentence = format!("{f}. Synthetic evidence only.");
            let target = ans
                .iter_mut()
                .find(|a| {
                    self.question(a["question_id"].as_str().unwrap_or_default())
                        .is_ok_and(|q| q["source"] != "owner")
                        && format!("{} {sentence}", a["answer"].as_str().unwrap_or_default())
                            .split_whitespace()
                            .count()
                            <= 60
                })
                .ok_or("flag answer slot")?;
            target["answer"] = json!(format!(
                "{} {sentence}",
                target["answer"].as_str().ok_or("answer")?
            ));
            flag_answers.insert(f.into(), target["question_id"].clone());
        }
        let filters=verdict.into_iter().map(|(f,v)|json!({"filter":f.parse::<i64>().unwrap_or_default(),"verdict":v,"fail_basis":basis.get(&f).cloned().unwrap_or_else(||json!([]))})).collect::<Vec<_>>();
        let p = self.dir.join(format!("answer-{label}.json"));
        write(
            &p,
            &json!({"schema_version":1,"pack_hash":pack["hash"],"registry_version":pack["registry_version"],"prompt_version":"synthetic-cli-acceptance-1","model_name":"synthetic-test-no-model","answered_at":CAPTURED,"answers":ans,"certainty_tier":if pack["stage"]=="light"{json!("a")}else{Value::Null},"filters":filters,"owner_notes":{},"run_note":null,"flag_answers":flag_answers}),
        )?;
        self.cli(["ingest", "--run", r, "--input", p.to_str().ok_or("path")?])
    }
}
fn citation(pack: &Value, q: &Value) -> R<(String, String)> {
    let source = q["source"].as_str().ok_or("source")?;
    let facts = &pack["computed_facts"];
    if source == "owner" || source == "computed" {
        let key = if source == "owner" {
            format!("owner:{}", q["id"].as_str().ok_or("id")?)
        } else {
            facts
                .as_object()
                .and_then(|o| {
                    o.iter()
                        .find(|(_, v)| v.as_str().is_some_and(|s| !s.trim().is_empty()))
                })
                .map(|(k, _)| k.clone())
                .ok_or("computed fact")?
        };
        if let Some(v) = facts.get(&key).and_then(Value::as_str) {
            return Ok((v.into(), format!("computed:{key}")));
        }
    }
    if source == "annual_report" || source == "proxy" {
        let preferred = if source == "annual_report" {
            ANNUAL
        } else {
            PROXY
        };
        for (i, s) in pack["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let text = s["text"].as_str().unwrap_or_default();
            if s["source"] == source {
                if let Some(n) = text.find(preferred) {
                    let line = s["start_line"].as_u64().unwrap_or_default()
                        + u64::try_from(text[..n].matches('\n').count()).unwrap_or_default();
                    return Ok((preferred.into(), format!("section:{i}:{line}")));
                }
            }
        }
    }
    Ok((String::new(), String::new()))
}

#[test]
fn synthetic_cli_acceptance_full_workflow() -> R {
    let temp = TempDir::new()?;
    let a = App::new(temp.path())?;
    let badsrc = fixture(&a.dir, "rejected-supplement")?;
    let invalid = a.dir.join("invalid-reported-facts.json");
    write(
        &invalid,
        &json!({"issuer_id":format!("cik:{CIK}"),"facts":[]}),
    )?;
    let failed = a.fail_cli([
        "refresh".to_owned(),
        "--fixture".into(),
        badsrc.display().to_string(),
        "--reported-facts".into(),
        invalid.display().to_string(),
        "--as-of".into(),
        AS_OF.into(),
        "--captured-at".into(),
        CAPTURED.into(),
    ])?;
    assert!(!failed.status.success());
    let stderr = String::from_utf8_lossy(&failed.stderr);
    assert!(
        stderr.contains("failed-refresh evidence archived as"),
        "{stderr}"
    );
    let receipts = fs::read_dir(a.store.join("failures"))?
        .map(|e| e.map(|x| x.path()))
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(receipts.len(), 1);
    let rec = read(&receipts[0])?;
    assert_eq!(rec["kind"], "blocked_refresh");
    assert!(rec["attempts"].as_array().is_some_and(|x| {
        x.iter()
            .any(|a| a["source"] == "local:reported-facts" && a["state"] == "failed")
    }));
    assert!(
        rec["gaps"]
            .as_array()
            .is_some_and(|x| x.iter().any(|g| g["code"] == "reported_facts_rejected"))
    );
    let initial = a.refresh("cheap")?;
    let qual = a.dir.join("qualification.json");
    a.cli([
        "qualify",
        "--snapshot",
        &initial,
        "--output",
        qual.to_str().ok_or("path")?,
    ])?;
    let q = read(&qual)?;
    assert_eq!(q["mode"], "fixture");
    assert_eq!(q["universe_members"], 4);
    let attempts = q["extraction_attempts"].as_u64().ok_or("attempts")?;
    let passed = q["extraction_passed"].as_u64().ok_or("passed")?;
    let failed = q["extraction_failed"].as_u64().ok_or("failed")?;
    assert!(passed > 0 && passed <= attempts);
    assert_eq!(passed + failed, attempts);
    assert_eq!(q["live_filing_qualification_passed"], false);
    a.owner(&initial)?;
    let pending = a.run(&initial, Some(CYCLE))?;
    let first = a.company(&pending, "initial")?;
    let cov: Value = serde_json::from_str(&a.cli(["coverage", "--run", &pending])?)?;
    assert_eq!(cov["universe"], 4);
    assert_eq!(cov["light_card"], 0);
    assert!(a.cli(["queue", "--run", &pending])?.contains(TICKER));
    assert_eq!(first["status"], "needs_research");
    let val = Decimal::from_str_exact(
        first["metrics"]["no_growth"]["value_per_share"]["value"]
            .as_str()
            .ok_or("value")?,
    )?;
    let growth = Decimal::from_str_exact(
        first["metrics"]["growth"]["value_per_share"]["value"]
            .as_str()
            .ok_or("growth")?,
    )?;
    let tol = Decimal::from_str_exact("0.00000000000000000001")?;
    assert!((val - Decimal::from_str_exact("23.01376263111645420490997702")?).abs() < tol);
    assert!((growth - Decimal::from_str_exact("24.95198125015130247733521776")?).abs() < tol);
    assert_eq!(a.run(&initial, Some(CYCLE))?, pending);
    assert_eq!(
        a.replay(&pending, "initial-repeat")?,
        fs::read(a.dir.join("initial.json"))?
    );
    let missing = a.company(
        &a.run(&a.refresh("missing_bridge")?, Some(CYCLE))?,
        "missing",
    )?;
    assert_eq!(missing["status"], "data_incomplete");
    assert!(
        missing["metrics"]["no_growth"]["value_per_share"]["value"]
            .as_str()
            .is_some_and(|s| s.to_lowercase().contains("cashandcashequivalents"))
    );
    let light = a.pack(&pending, "light", "initial", false)?;
    let refs = light["source_refs"]
        .as_array()
        .ok_or("refs")?
        .iter()
        .filter(|s| s["kind"] == "proxy")
        .map(|s| s["reference"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(refs, vec![Some("0000000002-26-000002/synthetic-proxy.htm")]);
    a.submit(&pending, &light, "light", None, false)?;
    let deep_run = a.run(&initial, Some(CYCLE))?;
    assert_eq!(
        a.company(&deep_run, "after-light")?["status"],
        "deep_review"
    );
    let mut packs = Vec::new();
    for part in DEEP {
        packs.push((part, a.pack(&deep_run, part, "regular", false)?));
    }
    let p12 = &packs
        .iter()
        .find(|(p, _)| *p == "deep12")
        .ok_or("deep12")?
        .1;
    a.submit(&deep_run, p12, "fabricated", Some(1), true)?;
    assert_ne!(
        a.company(&a.run(&initial, Some(CYCLE))?, "after-fabricated")?["status"],
        "rejected"
    );
    for (p, pack) in &packs {
        a.submit(&deep_run, pack, p, None, false)?;
    }
    let ready_run = a.run(&initial, Some(CYCLE))?;
    let ready = a.company(&ready_run, "ready")?;
    assert_eq!(ready["status"], "ready_for_decision", "{}", ready);
    let cv: Value = serde_json::from_str(&a.cli(["coverage", "--run", &ready_run])?)?;
    assert_eq!(cv["light_card"], 1);
    assert_eq!(cv["complete_deep"], 1);
    assert_ne!(
        a.company(&a.run(&initial, None)?, "no-note")?["status"],
        "ready_for_decision"
    );
    let note = hash(&a.cli(["run", "--snapshot", &initial, "--cycle-note", CYCLE])?)?;
    assert_eq!(a.company(&note, "note-only")?["status"], "deep_review");
    assert!(
        a.cli(["explain", "--run", &ready_run, "--ticker", TICKER])?
            .lines()
            .count()
            <= 80
    );
    a.cli([
        "decision", "--run", &ready_run, "--ticker", TICKER, "--action", "accept", "--reason",
        OWNER,
    ])?;
    let full = a.dir.join("owner-decision.json");
    a.cli([
        "explain",
        "--run",
        &ready_run,
        "--ticker",
        TICKER,
        "--full",
        full.to_str().ok_or("path")?,
    ])?;
    assert_eq!(read(&full)?["owner_decision"]["reason"], OWNER);
    assert_eq!(
        a.replay(&ready_run, "ready-repeat")?,
        fs::read(a.dir.join("ready.json"))?
    );
    let csvfile = a.dir.join("ready.csv");
    a.cli([
        "export",
        "--run",
        &ready_run,
        "--format",
        "csv",
        "--output",
        csvfile.to_str().ok_or("path")?,
    ])?;
    let mut rdr = csv::Reader::from_path(csvfile)?;
    let rows = rdr
        .deserialize::<std::collections::HashMap<String, String>>()
        .collect::<Result<Vec<_>, _>>()?;
    assert_eq!(rows.len(), 4);
    assert!(
        rows.iter()
            .any(|r| r.get("ticker").is_some_and(|s| s == TICKER)
                && r.get("status").is_some_and(|s| s == "ready_for_decision"))
    );
    let mismatch = a.company(&a.run(&a.refresh("mismatch")?, Some(CYCLE))?, "mismatch")?;
    assert_eq!(mismatch["status"], "data_incomplete");
    assert!(
        mismatch["reasons"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| {
                let s = r.as_str().unwrap_or_default().to_lowercase();
                s.contains("revenue") && s.contains("mismatch")
            }))
    );
    let stale_run = a.run(&a.refresh("non_reliance")?, Some(CYCLE))?;
    assert_eq!(a.company(&stale_run, "stale")?["status"], "needs_research");
    let diff = a.cli(["diff", "--from", &ready_run, "--to", &stale_run])?;
    assert!(diff.to_lowercase().contains("new filing"), "{diff}");
    a.submit(&deep_run, p12, "wrong-rejection", Some(1), false)?;
    let rejected_run = a.run(&initial, Some(CYCLE))?;
    assert_eq!(a.company(&rejected_run, "rejected")?["status"], "rejected");
    assert!(a.cli(["audit", "--run", &rejected_run])?.contains(TICKER));
    let near = a.cli(["near-miss", "--run", &rejected_run])?;
    assert!(
        near.contains(TICKER) && near.contains("exactly one"),
        "{near}"
    );
    for (p, _) in &packs {
        let blind = a.pack(&rejected_run, p, "audit", true)?;
        assert_ne!(
            blind["hash"],
            packs.iter().find(|(n, _)| n == p).ok_or("pack")?.1["hash"]
        );
        a.submit(&rejected_run, &blind, &format!("audit-{p}"), None, false)?;
    }
    let audited = a.cli(["audit", "--run", &a.run(&initial, Some(CYCLE))?])?;
    assert!(
        audited
            .lines()
            .filter(|l| l.starts_with('{'))
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| v["ticker"] == TICKER && v["disagreement"] == true),
        "{audited}"
    );
    assert_eq!(
        a.replay(&ready_run, "ready-after-ingest")?,
        fs::read(a.dir.join("ready.json"))?
    );
    let split = a.company(&a.run(&a.refresh("split")?, Some(CYCLE))?, "split")?;
    let splitval = Decimal::from_str_exact(
        split["metrics"]["no_growth"]["value_per_share"]["value"]
            .as_str()
            .ok_or("split")?,
    )?;
    assert!((val - Decimal::from(2) * splitval).abs() < tol);
    let growth_app = App::new(&a.dir.join("growth-scenario"))?;
    let gs = growth_app.refresh("growth_only")?;
    growth_app.owner(&gs)?;
    let gi = growth_app.run(&gs, Some(CYCLE))?;
    let gl = growth_app.pack(&gi, "light", "growth", false)?;
    growth_app.submit(&gi, &gl, "growth-light", None, false)?;
    let gr = growth_app.run(&gs, Some(CYCLE))?;
    for p in DEEP {
        if p != "deep6" {
            let pack = growth_app.pack(&gr, p, "growth", false)?;
            growth_app.submit(&gr, &pack, &format!("growth-{p}"), None, false)?;
        }
    }
    let blocked = growth_app.company(&growth_app.run(&gs, Some(CYCLE))?, "growth-blocked")?;
    assert_eq!(blocked["status"], "deep_review");
    assert!(
        blocked["reasons"]
            .as_array()
            .is_some_and(|rs| rs.iter().any(|r| r
                .as_str()
                .unwrap_or_default()
                .to_lowercase()
                .contains("filter 6")))
    );
    let p6 = growth_app.pack(&gr, "deep6", "growth", false)?;
    growth_app.submit(&gr, &p6, "growth-deep6", None, false)?;
    let grown = growth_app.company(&growth_app.run(&gs, Some(CYCLE))?, "growth-ready")?;
    assert_eq!(grown["status"], "ready_for_decision");
    assert_eq!(grown["chosen_lens"], "growth");
    Ok(())
}
