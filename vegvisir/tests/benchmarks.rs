//! Deterministic tool replay. Only fixed fixture code is compiled and executed here.
use serde_json::json;
use std::{fs, path::Path, process::Command};
use vegvisir_rust::{AgentHarness, AgentTask, ScriptedModel};

fn check(dir: &Path) -> anyhow::Result<bool> {
    let exe = dir.join("fixture-tests");
    let built = Command::new("rustc")
        .current_dir(dir)
        .args(["--edition=2024", "--test", "main.rs", "-o"])
        .arg(&exe)
        .output()?;
    Ok(built.status.success() && Command::new(exe).output()?.status.success())
}

fn replay(id: &str, original: &str, solution: &str, initially_green: bool) -> anyhow::Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("workspace");
    fs::create_dir(&dir)?;
    fs::write(dir.join("main.rs"), original)?;
    assert_eq!(check(&dir)?, initially_green);
    let mut actions = vec![
        json!({"thought":"Inspect the fixture", "action":"read_file","args":{"path":"main.rs"}}),
        json!({"thought":"Apply the known patch", "action":"write_file","args":{"path":"main.rs","content":solution}}),
    ];
    if id == "add-cli-option" {
        actions.push(json!({"thought":"Document the flag", "action":"write_file",
            "args":{"path":"README.md","content":"Use --upper for uppercase output."}}));
    }
    actions.push(json!({"thought":"Done","final":"Ready for independent verification."}));
    let model = ScriptedModel::from_json(actions)?;
    let mut harness = AgentHarness::with_options(model, &dir, None, true, false, None)?;
    let result = harness.run(AgentTask::new(id, &dir))?;
    assert_eq!(result.status, "completed");
    assert_eq!(fs::read_to_string(dir.join("main.rs"))?, solution);
    if id == "add-cli-option" {
        assert!(fs::read_to_string(dir.join("README.md"))?.contains("--upper"));
    }
    assert!(check(&dir)?);
    let artifacts = result.artifact_dir.expect("missing run evidence");
    let events = fs::read_to_string(artifacts.join("tool-events.jsonl"))?;
    assert!(events.contains("read_file") && events.contains("write_file"));
    assert!(artifacts.join("manifest.json").is_file());
    Ok(())
}

#[test]
fn rust_compile_fix() -> anyhow::Result<()> {
    let src = "fn increment(n: u32) -> u32 { n + 1; }\n#[test] fn increments(){ assert_eq!(increment(1), 2); }";
    replay("rust-compile-fix", src, &src.replace("1;", "1"), false)
}

#[test]
fn refactor_with_tests() -> anyhow::Result<()> {
    let src = "fn positive(n:i32)->bool { if n > 0 { true } else { false } }
        #[test] fn signs(){ assert!(positive(2)); assert!(!positive(0)); assert!(!positive(-1)); }";
    replay(
        "refactor-with-tests",
        src,
        &src.replace("if n > 0 { true } else { false }", "n > 0"),
        true,
    )
}

#[test]
fn add_cli_option() -> anyhow::Result<()> {
    let src = r#"fn greet(args:&[String])->String { "hello".into() }
        fn main(){ println!("{}", greet(&std::env::args().collect::<Vec<_>>())); }
        #[test] fn original(){assert_eq!(greet(&[]), "hello");}"#;
    let patched = src.replace(
        r#""hello".into()"#,
        r#"if args.iter().any(|a| a=="--upper") { "HELLO".into() } else { "hello".into() }"#,
    ) + r#"#[test] fn upper(){assert_eq!(greet(&["--upper".into()]), "HELLO");}"#;
    replay("add-cli-option", src, &patched, true)
}
