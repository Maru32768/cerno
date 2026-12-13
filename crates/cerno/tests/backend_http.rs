use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
use std::time::{Duration, Instant};

use cerno::backend::gemini::{GeminiDecisionAdapter, build_gemini_request_body};
use cerno::backend::secret::Secret;
use cerno::backend::systemone::{SystemOneAdapter, build_systemone_request_body};
use cerno::backend::{BackendCallError, DecisionBackend};
use cerno_kernel::authority::{
    Authority, BudgetState, ModelGrant, PermittedRequest, ProviderKind, TrustBoundary,
    VerifiedRepoTrust,
};
use cerno_kernel::gate::{Cause, DefectCause, TransientCause, UnjudgeableReason};
use cerno_kernel::primitives::{ModelPin, Score};

#[expect(clippy::expect_used, reason = "offline mock HTTP server test helper")]
fn spawn_one_shot_server(
    status_line: &'static str,
    extra_headers: &'static str,
    response_body: &'static str,
) -> (String, thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .expect("timeout");
        // Drain full HTTP headers + Content-Length body before responding so Windows TCP does not
        // send RST while the client is still writing the request body.
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let mut expected_total: Option<usize> = None;
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk[..n]);
                    if expected_total.is_none()
                        && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        let hdr_end = pos + 4;
                        let hdr_text = String::from_utf8_lossy(&raw[..hdr_end]);
                        let cl = hdr_text
                            .lines()
                            .find_map(|l| {
                                let (k, v) = l.split_once(':')?;
                                k.eq_ignore_ascii_case("content-length")
                                    .then(|| v.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        expected_total = Some(hdr_end + cl);
                    }
                    if let Some(total) = expected_total
                        && raw.len() >= total
                    {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let req_text = String::from_utf8_lossy(&raw).into_owned();
        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra_headers}\r\n{response_body}",
            response_body.len()
        );
        stream.write_all(resp.as_bytes()).expect("write response");
        stream.flush().expect("flush response");
        drop(stream.shutdown(std::net::Shutdown::Write));
        req_text
    });
    (format!("http://{addr}/endpoint"), handle)
}

#[expect(clippy::expect_used, reason = "test authority helper")]
fn permit_for_test(provider: ProviderKind, model: &str, body: Vec<u8>) -> PermittedRequest {
    let pin = ModelPin::try_new(model).expect("valid model pin");
    let boundary = match provider {
        ProviderKind::LocalSystemOne => TrustBoundary::LocalLoopback,
        ProviderKind::Gemini | ProviderKind::TypeSafe | ProviderKind::OpenRouter => {
            TrustBoundary::ExternalPaidProvider
        }
    };
    let grant = ModelGrant::try_new(provider, pin, boundary).expect("valid grant");
    let mut grants = BTreeSet::new();
    grants.insert(grant.clone());
    let trust = VerifiedRepoTrust {
        repo_label: "test/repo".into(),
        local_path_verified: true,
        remote_corroborated: true,
    };
    let auth = Authority::from_user_grant(&trust, true, true, grants, 10, 100_000, 65_536);
    let mut budget = BudgetState::new();
    auth.permit(&grant, body, false, false, 1, &mut budget)
        .expect("permitted")
}

#[test]
fn gemini_adapter_sends_api_key_header_and_parses_exact_decimal_ppm() {
    let body = r#"{"answers":{"q1":{"confidence":0.9426544288029526,"noul":0.9426544288029526,"type":"noul"}},"usage":{"total_tokens":108,"total_input_tokens":108,"total_output_tokens":0}}"#;
    let (url, handle) = spawn_one_shot_server("200 OK", "", body);

    let secret = Secret::try_new("test-gemini-key").unwrap();
    let adapter = GeminiDecisionAdapter::try_loopback_for_test(url, secret).unwrap();

    let mut qs = BTreeMap::new();
    qs.insert(
        "q1".to_string(),
        "Does comment contradict code?".to_string(),
    );
    let pin = ModelPin::try_new("gemini-decision-1").unwrap();
    let req_bytes = build_gemini_request_body(&pin, "// doc\nfn f() {}", &qs).unwrap();
    let permitted = permit_for_test(ProviderKind::Gemini, "gemini-decision-1", req_bytes);

    let obs = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert_eq!(obs.score, Score::try_from_ppm(942_654).unwrap());
    assert_eq!(obs.raw_decimal, "0.9426544288029526");
    assert_eq!(obs.input_tokens, 108);
    assert_eq!(obs.reported_model, None);

    let captured = handle.join().unwrap();
    assert!(
        captured
            .to_ascii_lowercase()
            .contains("x-goog-api-key: test-gemini-key")
    );
}

#[test]
fn systemone_adapter_sends_bearer_header_and_parses_model_and_tokens() {
    let body = r#"{"model":"jev-1.14.0","answers":{"q1":{"type":"noul","noul":0.97},"q2":{"type":"noul","noul":0.12}},"usage":{"input_tokens":291,"output_tokens":21}}"#;
    let (url, handle) = spawn_one_shot_server("200 OK", "", body);

    let secret = Secret::try_new("test-jev-key").unwrap();
    let adapter = SystemOneAdapter::try_typesafe_loopback_for_test(url, secret).unwrap();

    let mut qs = BTreeMap::new();
    qs.insert("q1".to_string(), "Contradicts?".to_string());
    qs.insert("q2".to_string(), "Restates?".to_string());
    let pin = ModelPin::try_new("jev-1.14.0").unwrap();
    let req_bytes = build_systemone_request_body(&pin, "// doc\nfn f() {}", &qs).unwrap();
    let permitted = permit_for_test(ProviderKind::TypeSafe, "jev-1.14.0", req_bytes);

    let batch = adapter
        .ask_batch(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert_eq!(batch.reported_model.as_deref(), Some("jev-1.14.0"));
    assert_eq!(batch.input_tokens, 291);
    assert_eq!(batch.answers["q1"].1, Score::try_from_ppm(970_000).unwrap());
    assert_eq!(batch.answers["q2"].1, Score::try_from_ppm(120_000).unwrap());

    let captured = handle.join().unwrap();
    assert!(
        captured
            .to_ascii_lowercase()
            .contains("authorization: bearer test-jev-key")
    );
}

#[expect(clippy::expect_used, reason = "test request builder helper")]
fn sample_gemini_body() -> Vec<u8> {
    let mut qs = BTreeMap::new();
    qs.insert(
        "q1".to_string(),
        "Does comment contradict code?".to_string(),
    );
    let pin = ModelPin::try_new("gemini-decision-1").expect("valid pin");
    build_gemini_request_body(&pin, "// doc\nfn f() {}", &qs).expect("valid body")
}

#[test]
fn http_error_codes_classify_strictly_and_never_follow_redirects() {
    // 429 -> Retryable RateLimited preserving PermittedRequest
    let (url429, h429) = spawn_one_shot_server("429 Too Many Requests", "", r#"{"error":"rate"}"#);
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url429, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Retryable {
            cause: Cause::Transient(TransientCause::RateLimited),
            ..
        }
    ));
    assert!(h429.join().is_ok());

    // 400 structured safety block -> Terminal Unjudgeable(ProviderDeclined)
    let (url400s, h400s) = spawn_one_shot_server(
        "400 Bad Request",
        "",
        r#"{"error":{"code":"prohibited_content"}}"#,
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url400s, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
        }
    ));
    assert!(h400s.join().is_ok());

    // 400 INVALID_ARGUMENT whose free-text message mentions "safety" -> Defect(RequestRejected), NOT ProviderDeclined
    let (url400msg, h400msg) = spawn_one_shot_server(
        "400 Bad Request",
        "",
        r#"{"error":{"code":400,"status":"INVALID_ARGUMENT","message":"invalid safety setting parameter"}}"#,
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url400msg, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::RequestRejected),
        }
    ));
    assert!(h400msg.join().is_ok());

    // 302 redirect -> never followed (`max_redirects(0)`), returns Terminal RequestRejected
    let (url302, h302) = spawn_one_shot_server(
        "302 Found",
        "Location: http://127.0.0.1:1/steal-key\r\n",
        "",
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url302, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::RequestRejected),
        }
    ));
    assert!(h302.join().is_ok());
}

#[test]
fn rejects_model_mismatch_question_id_mismatch_and_out_of_range_scores() {
    // Mismatched model in body is rejected BEFORE touching the network.
    let adapter = GeminiDecisionAdapter::try_loopback_for_test(
        "http://127.0.0.1:1/unreachable".into(),
        Secret::try_new("k").unwrap(),
    )
    .unwrap();
    let wrong_model_body =
        br#"{"model":"other-model-v2","input":"x","questions":{"q1":{"type":"noul","instructions":"?"}}}"#
            .to_vec();
    let permitted = permit_for_test(ProviderKind::Gemini, "gemini-decision-1", wrong_model_body);
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        }
    ));

    // Response with mismatched question ID is rejected as InvariantBroken.
    let (url_qid, h_qid) = spawn_one_shot_server(
        "200 OK",
        "",
        r#"{"answers":{"wrong_id":{"type":"noul","noul":0.50}},"usage":{"total_input_tokens":10}}"#,
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url_qid, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        }
    ));
    assert!(h_qid.join().is_ok());

    // Gemini out-of-range score (1.0 > 0.99) is rejected as InvariantBroken.
    let (url_oor, h_oor) = spawn_one_shot_server(
        "200 OK",
        "",
        r#"{"answers":{"q1":{"type":"noul","noul":1.0}},"usage":{"total_input_tokens":10}}"#,
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url_oor, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Defect(DefectCause::InvariantBroken),
        }
    ));
    assert!(h_oor.join().is_ok());

    // Explicit `"type":"refusal"` yields ProviderDeclined; missing `noul` without refusal yields InvariantBroken.
    let (url_ref, h_ref) = spawn_one_shot_server(
        "200 OK",
        "",
        r#"{"answers":{"q1":{"type":"refusal"}},"usage":{"total_input_tokens":10}}"#,
    );
    let adapter =
        GeminiDecisionAdapter::try_loopback_for_test(url_ref, Secret::try_new("k").unwrap())
            .unwrap();
    let permitted = permit_for_test(
        ProviderKind::Gemini,
        "gemini-decision-1",
        sample_gemini_body(),
    );
    let err = adapter
        .ask(permitted, Instant::now() + Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(
        err,
        BackendCallError::Terminal {
            cause: Cause::Unjudgeable(UnjudgeableReason::ProviderDeclined),
        }
    ));
    assert!(h_ref.join().is_ok());
}

#[test]
fn loopback_constructors_reject_non_loopback_hosts_and_userinfo_spoofing() {
    for bad in [
        "https://evil.example.com/v1beta/decisions",
        "http://127.0.0.1:80@evil.example.com/v1/systemone",
        "http://localhost@evil.example.com:11434/v1/systemone",
        "http://127.0.0.1.evil.com:11434/v1/systemone",
        "https://127.0.0.1:11434/v1/systemone",
        "http://127.0.0.1/no-port",
    ] {
        assert!(
            GeminiDecisionAdapter::try_loopback_for_test(bad.into(), Secret::try_new("k").unwrap())
                .is_none(),
            "accepted forbidden loopback URL {bad}"
        );
        assert!(
            SystemOneAdapter::try_local_loopback(bad.into()).is_none(),
            "accepted forbidden local URL {bad}"
        );
    }
    assert!(
        SystemOneAdapter::try_local_loopback("http://127.0.0.1:11434/v1/systemone".into())
            .is_some()
    );
    assert!(
        SystemOneAdapter::try_local_loopback("http://[::1]:11434/v1/systemone".into()).is_some()
    );
}
