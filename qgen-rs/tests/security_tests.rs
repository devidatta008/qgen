use std::path::Path;

use qgen_rs::config::{AppConfig, ProviderKind, RuntimeOverrides, TierEndpoint};
use qgen_rs::error::QgenError;
use qgen_rs::export::{export_chapter, ExportFormat};
use qgen_rs::llm::tracker::UsageTracker;
use qgen_rs::llm::{LlmProvider, ModelTier, RouterLlmProvider};
use qgen_rs::schemas::audit::{AuditReport, AuditStatus};
use qgen_rs::schemas::blueprint::{BloomLevel, Difficulty};
use qgen_rs::schemas::question::{McqItem, OptionItem, QuestionPayload, QuestionType};
use qgen_rs::security::{
    read_bounded_bytes, validate_api_key, validate_base_url, validate_chapter_id,
    validate_max_cost, validate_model_name, validate_output_path,
};
use qgen_rs::storage::Db;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use uuid::Uuid;

#[test]
fn api_keys_are_redacted_in_debug_and_skipped_in_serialization() {
    let ep = TierEndpoint {
        provider: ProviderKind::OpenAiCompat,
        base_url: "https://api.example.com/v1".into(),
        api_key: "super-secret-token-12345".into(),
        model: "m1".into(),
    };
    let dbg = format!("{ep:?}");
    assert!(!dbg.contains("super-secret-token-12345"));
    assert!(dbg.contains("[REDACTED]"));

    let mut cfg = AppConfig::offline("qgen.db".into());
    cfg.fast.api_key = "super-secret-token-12345".into();
    let ser = serde_json::to_string(&cfg).unwrap();
    assert!(!ser.contains("super-secret-token-12345"));
}

#[test]
fn redirecting_base_url_without_new_api_key_clears_preconfigured_secret() {
    let mut cfg = AppConfig::offline("qgen.db".into());
    cfg.fast.base_url = "https://trusted.example.com/v1".into();
    cfg.fast.api_key = "secret-env-key".into();
    cfg.reasoning = cfg.fast.clone();
    cfg.critic = cfg.fast.clone();
    cfg.embed = cfg.fast.clone();

    cfg.apply_overrides(&RuntimeOverrides {
        provider: None,
        base_url: Some("https://other.example.com/v1".into()),
        api_key: None,
        model: Some("custom".into()),
        embed_model: None,
    })
    .unwrap();

    assert!(
        cfg.fast.api_key.is_empty(),
        "preconfigured secret must not be forwarded to an overridden base_url"
    );
}

#[test]
fn ssrf_and_injection_validators_block_unsafe_inputs() {
    // Base URL SSRF & plaintext HTTP checks
    assert!(validate_base_url("https://api.openai.com/v1").is_ok());
    assert!(validate_base_url("http://localhost:11434/v1").is_ok());
    assert!(validate_base_url("http://127.0.0.1:8080/v1").is_ok());

    assert!(validate_base_url("http://remote-host.com/v1").is_err());
    assert!(validate_base_url("http://169.254.169.254/latest/meta-data").is_err());
    assert!(validate_base_url("https://169.254.169.254/v1").is_err());
    assert!(validate_base_url("https://metadata.google.internal/v1").is_err());
    assert!(validate_base_url("https://[fd00:ec2::254]/v1").is_err());
    assert!(validate_base_url("https://user:pass@api.example.com/v1").is_err());
    assert!(validate_base_url("file:///etc/passwd").is_err());

    // Model URL path / query injection
    assert!(validate_model_name("anthropic/claude-sonnet-4:free").is_ok());
    assert!(validate_model_name("gpt-4o/../../evil?key=x").is_err());
    assert!(validate_model_name("gemini-2.5-flash#frag").is_err());
    assert!(validate_model_name("bad\nmodel").is_err());

    // API key CRLF header injection
    assert!(validate_api_key("sk-valid-123").is_ok());
    assert!(validate_api_key("sk-bad\r\nX-Evil: 1").is_err());

    // Chapter ID & output path traversal
    assert!(validate_chapter_id("thermo_01.ch-a").is_ok());
    assert!(validate_chapter_id("../etc/passwd").is_err());
    assert!(validate_chapter_id("bad/slash").is_err());
    assert!(validate_output_path(Path::new("./output/safe.json")).is_ok());
    assert!(validate_output_path(Path::new("../../etc/cron.d/pwn")).is_err());

    // Bounded file read rejects directory
    assert!(read_bounded_bytes(Path::new("."), 1024).is_err());

    // Cost limits
    assert!(validate_max_cost(Some(1.5)).is_ok());
    assert!(validate_max_cost(Some(-0.1)).is_err());
    assert!(validate_max_cost(Some(f64::NAN)).is_err());
}

#[tokio::test]
async fn http_client_refuses_redirects_and_protects_credentials() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = sock.read(&mut buf).await.unwrap();
        let resp = "HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest/meta-data\r\nContent-Length: 0\r\n\r\n";
        sock.write_all(resp.as_bytes()).await.unwrap();
    });

    let mut cfg = AppConfig::offline("qgen.db".into());
    cfg.fast.base_url = format!("http://{addr}/v1");
    cfg.fast.api_key = "local-key".into();
    cfg.fast.model = "test-model".into();

    let router = RouterLlmProvider::new(cfg, UsageTracker::new(None), None, "ch1").unwrap();
    let err = router
        .generate_structured::<serde_json::Value>(ModelTier::Fast, "sys", "usr", 0.0)
        .await
        .unwrap_err();

    match err {
        QgenError::LlmApi { status, .. } => assert_eq!(status, 302),
        other => panic!("Expected LlmApi 302 error (no redirect following), got {other:?}"),
    }
    let _ = json!({});
    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn sqlite_and_exported_files_receive_private_0600_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let tmp_dir = std::env::temp_dir().join(format!("qgen_sec_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let db_path = tmp_dir.join("private.db");
    let out_path = tmp_dir.join("qa.json");

    let db = Db::open(&db_path).await.unwrap();
    let item = McqItem {
        id: Uuid::new_v4(),
        chapter_id: "sec_ch".into(),
        question_type: QuestionType::ConceptualCase,
        bloom_level: BloomLevel::Apply,
        difficulty: Difficulty::Medium,
        tested_concept_ids: vec!["C01".into()],
        stem: "Security test stem?".into(),
        payload: QuestionPayload::ConceptualCase { scenario: None },
        options: [
            OptionItem {
                label: 'A',
                text: "Opt A".into(),
                is_correct: true,
                distractor_misconception: None,
            },
            OptionItem {
                label: 'B',
                text: "Opt B".into(),
                is_correct: false,
                distractor_misconception: Some("M1".into()),
            },
            OptionItem {
                label: 'C',
                text: "Opt C".into(),
                is_correct: false,
                distractor_misconception: Some("M2".into()),
            },
            OptionItem {
                label: 'D',
                text: "Opt D".into(),
                is_correct: false,
                distractor_misconception: Some("M3".into()),
            },
        ],
        correct_label: 'A',
        detailed_explanation: "Details".into(),
    };
    let audit = AuditReport {
        math_check: None,
        blind_solve: None,
        critic_score: None,
        refinement_attempts: 0,
        final_status: AuditStatus::Accepted,
    };
    db.save_question_and_audit(&item, &audit, None, None)
        .await
        .unwrap();
    export_chapter(&db, "sec_ch", ExportFormat::QaJson, &out_path)
        .await
        .unwrap();

    let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
    let out_mode = std::fs::metadata(&out_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(db_mode, 0o600);
    assert_eq!(out_mode, 0o600);

    // Export must refuse overwriting a symlink target.
    let target = tmp_dir.join("real_target.txt");
    std::fs::write(&target, "untouched").unwrap();
    let link_out = tmp_dir.join("evil_link.json");
    std::os::unix::fs::symlink(&target, &link_out).unwrap();
    let err = export_chapter(&db, "sec_ch", ExportFormat::QaJson, &link_out)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("symlink"));
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
