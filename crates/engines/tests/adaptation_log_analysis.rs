#![cfg(windows)]

use serde_json::{Value, json};
use std::{fs, path::Path, process::Command};

fn analyze(entries: &[Value], detail: bool) -> Value {
    let project = tempfile::tempdir().unwrap();
    fs::create_dir(project.path().join("logs")).unwrap();
    let rows = entries.iter().enumerate().map(|(index, entry)| {
        json!({"schemaVersion":2,"runId":"fixture-run","at":format!("2025-01-01T00:00:{index:02}Z"),"turn":1,"entry":entry}).to_string()
    }).collect::<Vec<_>>().join("\n");
    fs::write(
        project.path().join("logs/adaptation-20250101.jsonl"),
        rows + "\n",
    )
    .unwrap();
    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/analyze-adaptation-log.ps1");
    let mut command = Command::new("pwsh");
    command
        .args(["-NoProfile", "-File"])
        .arg(script)
        .arg("-ProjectDirectory")
        .arg(project.path());
    if detail {
        command.arg("-Detail");
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn metrics(checks: u64, samples: u64, bytes: u64, hits: u64, ms: u64) -> Value {
    json!({"checks":checks,"sampleCount":samples,"sampleBytes":bytes,"cacheHits":hits,"elapsedMs":ms})
}

#[test]
fn sample_time_is_a_measured_subset_of_parent_time_and_builds_are_comparable() {
    let entries = [
        json!({"operation":"run-start","softwareVersion":"0.1.0","buildGitHash":"fixture-build","maximumOutputTokens":64000,"analysisRequestTimeoutMs":600000}),
        json!({"operation":"local-preparation","elapsedMs":1000,"sampleChecks":metrics(1,2,300,1,200)}),
        json!({"operation":"model","status":"completed","elapsedMs":1500,"apiMs":1000,"waitingMs":450}),
        json!({"operation":"tool-end","tool":"run_engine_python","call":{"id":"probe","name":"run_engine_python"},"success":true,"elapsedMs":5000,"sampleChecks":metrics(2,3,600,0,1000)}),
    ];
    for detail in [false, true] {
        let result = analyze(&entries, detail);
        assert_eq!(result["runs"][0]["buildGitHash"], "fixture-build");
        assert_eq!(result["runs"][0]["maximumOutputTokens"], 64000);
        assert_eq!(result["runs"][0]["analysisRequestTimeoutMs"], 600000);
        assert_eq!(result["timing"]["toolSeconds"], 5.0);
        assert_eq!(result["timing"]["apiSeconds"], 1.0);
        assert_eq!(result["timing"]["waitingSeconds"], 0.45);
        let samples = &result["sampleChecks"];
        assert_eq!(samples["seconds"], 1.2);
        assert_eq!(samples["sampleCount"], 5.0);
        assert_eq!(samples["sampleBytes"], 900.0);
        assert_eq!(samples["cacheHits"], 1.0);
        assert_eq!(samples["cacheHitRate"], 0.3333);
        assert_eq!(samples["localPreparationSeconds"], 0.2);
        assert_eq!(samples["toolSeconds"], 1.0);
        assert_eq!(samples["unmeasuredScopes"], 0);
        if detail {
            assert_eq!(result["sampleCheckEvents"].as_array().unwrap().len(), 2);
        }
    }
}

#[test]
fn verification_summary_keeps_coverage_and_source_scope() {
    let result = analyze(
        &[
            json!({"operation":"run-start","softwareVersion":"0.1.0","buildGitHash":"fixture-build"}),
            json!({"operation":"tool-end","call":{"id":"verification","name":"test_adapter","selectors":{}},"success":true,"result":{
                "passed":true,"stage":"finish-ready","coveragePending":true,
                "units":70,"extractedSourceCount":1,"extractedSources":{"aux.json":70}}}),
        ],
        false,
    );
    let last = &result["milestones"]["lastFullVerification"];
    assert_eq!(last["passed"], true);
    assert_eq!(last["coveragePending"], true);
    assert_eq!(last["units"], 70);
    assert_eq!(last["extractedSourceCount"], 1);
    assert_eq!(last["extractedSources"], json!({"aux.json":70}));
}

#[test]
fn summary_exposes_local_preparation_evidence_and_skip_reasons() {
    let candidates = json!([{"format":"Qlie","evidence":["FilePackVer3.1"]}]);
    let skips = json!([{"stage":"archive-trial","code":"missing-key-file",
        "details":{"format":"Qlie","requiredFile":"DLL/key.fkey"}}]);
    let trials = json!([{"format":"Qlie","status":"unsupported-layout","stage":"index"}]);
    let entries = [json!({"operation":"local-preparation",
        "discoveryCandidates":candidates,"preparationSkips":skips,"automaticArchiveTrials":trials,
        "automaticTemplate":{"stage":"verification","status":"incomplete","diagnostics":["translation readback"]}})];
    for detail in [false, true] {
        let result = analyze(&entries, detail);
        let preparation = &result["runs"][0]["localPreparation"];
        assert_eq!(preparation["discoveryCandidates"], candidates);
        assert_eq!(preparation["skips"], skips);
        assert_eq!(preparation["archiveTrials"], trials);
        assert_eq!(preparation["template"]["stage"], "verification");
        assert_eq!(
            preparation["template"]["diagnostics"],
            json!(["translation readback"])
        );
    }
}

#[test]
fn legacy_and_mixed_logs_keep_unmeasured_categories_unknown() {
    for measured_scope in [None, Some("local-preparation"), Some("tool-end")] {
        let mut entries = vec![
            json!({"operation":"run-start","softwareVersion":"0.1.0","buildGitHash":"unknown"}),
            json!({"operation":"local-preparation","elapsedMs":1000}),
            json!({"operation":"tool-end","tool":"run_engine_python","call":{"id":"probe","name":"run_engine_python"},"elapsedMs":5000}),
            json!({"operation":"model","status":"completed","elapsedMs":1500}),
        ];
        if let Some(scope) = measured_scope {
            let index = if scope == "local-preparation" { 1 } else { 2 };
            entries[index]["sampleChecks"] = metrics(1, 1, 100, 0, 200);
        }
        let result = analyze(&entries, false);
        assert!(result["runs"][0]["localPreparation"].is_null());
        assert_eq!(result["coverage"]["missingBuildIdentity"], 1);
        assert!(result["runs"][0]["maximumOutputTokens"].is_null());
        assert!(result["runs"][0]["analysisRequestTimeoutMs"].is_null());
        assert!(result["timing"]["apiSeconds"].is_null());
        assert!(result["timing"]["waitingSeconds"].is_null());
        assert_eq!(result["streams"]["unmeasuredAttempts"], 1);
        assert!(result["streams"]["streamSeconds"].is_null());
        assert!(result["streams"]["maximumIdleSeconds"].is_null());
        let summary = &result["sampleChecks"];
        if measured_scope.is_none() {
            for field in [
                "seconds",
                "sampleCount",
                "sampleBytes",
                "cacheHits",
                "localPreparationSeconds",
                "toolSeconds",
            ] {
                assert!(summary[field].is_null(), "{field}: {summary}");
            }
            assert_eq!(summary["unmeasuredScopes"], 2);
        } else {
            let missing = if measured_scope == Some("tool-end") {
                "localPreparationSeconds"
            } else {
                "toolSeconds"
            };
            assert!(summary[missing].is_null(), "{summary}");
            assert_eq!(summary["unmeasuredScopes"], 1);
            assert_eq!(summary["cacheHits"], 0.0);
        }
    }
}

#[test]
fn stream_metrics_keep_last_attempt_scope_and_aggregate_only_measured_values() {
    let entries = [
        json!({"operation":"run-start","analysisStreaming":true,"analysisFirstResponseTimeoutMs":180000,"analysisStreamIdleTimeoutMs":300000}),
        json!({"operation":"model","status":"completed","apiMs":5000,"waitingMs":500,"streamAttempt":{"firstResponseMs":200,"maximumIdleMs":1000,"streamDurationMs":2500,"timeoutStage":null}}),
        json!({"operation":"model","status":"failed","apiMs":2200,"streamAttempt":{"firstResponseMs":100,"maximumIdleMs":2000,"streamDurationMs":2100,"timeoutStage":"stream-idle"}}),
        json!({"operation":"model","status":"failed","streamAttempt":{"firstResponseMs":null,"maximumIdleMs":null,"streamDurationMs":null,"timeoutStage":"first-response"}}),
        json!({"operation":"model","status":"completed"}),
    ];
    for detail in [false, true] {
        let result = analyze(&entries, detail);
        let run = &result["runs"][0];
        assert_eq!(run["analysisStreaming"], true);
        assert_eq!(run["analysisFirstResponseTimeoutMs"], 180000);
        assert_eq!(run["analysisStreamIdleTimeoutMs"], 300000);
        assert!(run["analysisRequestTimeoutMs"].is_null());
        let streams = &result["streams"];
        assert_eq!(streams["measuredAttempts"], 3);
        assert_eq!(streams["unmeasuredAttempts"], 1);
        assert_eq!(streams["durationMeasuredAttempts"], 2);
        assert_eq!(streams["maximumFirstResponseSeconds"], 0.2);
        assert_eq!(streams["maximumIdleSeconds"], 2.0);
        assert_eq!(streams["streamSeconds"], 4.6);
        assert_eq!(streams["firstResponseTimeouts"], 1);
        assert_eq!(streams["idleTimeouts"], 1);
        assert_eq!(result["timing"]["apiSeconds"], 7.2);
        assert_eq!(run["streams"], *streams);
        if detail {
            assert_eq!(
                result["modelTurns"][0]["streamAttempt"]["maximumIdleMs"],
                1000
            );
            assert_eq!(
                result["modelTurns"][2]["streamAttempt"]["timeoutStage"],
                "first-response"
            );
            assert!(result["modelTurns"][3]["streamAttempt"].is_null());
        }
    }
}

#[test]
fn call_id_lookup_honors_committed_history_bytes_and_strips_reasoning_provider_data() {
    let project = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("logs")).unwrap();
    fs::create_dir_all(project.path().join("adaptation/current")).unwrap();
    let log_row = json!({
        "schemaVersion": 2,
        "runId": "run-1",
        "at": "2025-01-01T00:00:05Z",
        "turn": 4,
        "entry": {
            "operation": "tool-end",
            "tool": "test_adapter",
            "call": {"id": "call_22", "name": "test_adapter", "selectors": {"path": "src/adapter.py"}},
            "success": false,
            "elapsedMs": 1200,
            "error": "validation failed"
        }
    });
    let log_start = json!({
        "schemaVersion": 2,
        "runId": "run-1",
        "at": "2025-01-01T00:00:04Z",
        "turn": 4,
        "entry": {"operation": "tool-start", "call": {"id": "call_22", "name": "test_adapter"}}
    });
    let differently_cased_start = json!({
        "schemaVersion": 2,
        "runId": "run-1",
        "at": "2025-01-01T00:00:03Z",
        "turn": 4,
        "entry": {"operation": "tool-start", "call": {"id": "CALL_22", "name": "wrong_tool"}}
    });
    fs::write(
        project.path().join("logs/adaptation-20250101.jsonl"),
        format!("{differently_cased_start}\n{log_start}\n{log_row}\n"),
    )
    .unwrap();

    let differently_cased_message = json!({
        "role": "assistant",
        "toolCalls": [{"id":"CALL_22", "name":"wrong_tool", "arguments":"{}"}]
    });
    let differently_cased_result = json!({
        "role": "tool", "toolCallId": "CALL_22", "content": "wrong result"
    });
    let committed_line_1 = json!({
        "role": "assistant",
        "providerData": [
            {"type": "reasoning", "encrypted_content": format!("SECRET_REASONING_BLOB_DO_NOT_DUMP{}", "漢".repeat(22000))},
            {"type": "function_call", "call_id": "call_22", "name": "test_adapter", "arguments": "{\"resourcePatterns\":[\"漢字.bin\"]}"}
        ]
    })
    .to_string();
    let committed_line_2 = json!({
        "role": "tool",
        "call_id": "call_22",
        "content": "{\"passed\":false,\"error\":\"unregistered variant blocked 中文\"}"
    })
    .to_string();
    let committed = format!(
        "{differently_cased_message}\n{differently_cased_result}\n{committed_line_1}\n{committed_line_2}\n"
    );
    let committed_bytes = committed.len() as u64;
    let uncommitted_call = json!({
        "role":"assistant", "toolCalls":[{"id":"call_tail", "name":"uncommitted_tool", "arguments":"{}"}]
    });
    let uncommitted_result = json!({
        "role":"tool", "toolCallId":"call_tail", "content":"VALID_UNCOMMITTED_TAIL"
    });
    fs::write(
        project
            .path()
            .join("adaptation/current/session-history.jsonl"),
        format!("{committed}{uncommitted_call}\n{uncommitted_result}\n"),
    )
    .unwrap();
    fs::write(
        project.path().join("adaptation/current/session.json"),
        json!({
            "historyStorage": {"bytes": committed_bytes, "count": 4, "base": 0, "offset": 0, "digest": "abc"},
            "notes": "confirmed script layout",
            "releaseFiles": [{"path": "src/adapter.py", "role": "source"}],
            "verificationDiagnostics": [{"code": "variant-blocked"}]
        })
        .to_string(),
    )
    .unwrap();

    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/analyze-adaptation-log.ps1");
    let output = Command::new("pwsh")
        .args(["-NoProfile", "-File"])
        .arg(&script)
        .arg("-ProjectDirectory")
        .arg(project.path())
        .args(["-CallId", "call_22", "-SessionSummary"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw_stdout = String::from_utf8(output.stdout).unwrap();
    assert!(!raw_stdout.contains("SECRET_REASONING_BLOB_DO_NOT_DUMP"));
    assert!(!raw_stdout.contains("VALID_UNCOMMITTED_TAIL"));
    let parsed: Value = serde_json::from_str(&raw_stdout).unwrap();
    assert_eq!(parsed["callId"], "call_22");
    assert_eq!(parsed["logEvents"].as_array().unwrap().len(), 2);
    assert_eq!(parsed["logEvents"][0]["tool"], "test_adapter");
    assert_eq!(parsed["session"]["historySource"], "session-history.jsonl");
    assert_eq!(parsed["session"]["committedBytes"], committed_bytes);
    assert_eq!(parsed["session"]["call"]["name"], "test_adapter");
    assert_eq!(
        parsed["session"]["call"]["source"],
        "providerData.function_call"
    );
    assert!(
        parsed["session"]["call"]["argumentsPreview"]
            .as_str()
            .unwrap()
            .contains("漢字.bin")
    );
    assert!(
        parsed["session"]["result"]["contentPreview"]
            .as_str()
            .unwrap()
            .contains("unregistered variant blocked 中文")
    );
    assert_eq!(parsed["sessionSummary"]["releaseFileCount"], 1);
    assert_eq!(
        parsed["sessionSummary"]["notesPreview"],
        "confirmed script layout"
    );

    let tail_lookup = Command::new("pwsh")
        .args(["-NoProfile", "-File"])
        .arg(script)
        .arg("-ProjectDirectory")
        .arg(project.path())
        .args(["-CallId", "call_tail"])
        .output()
        .unwrap();
    assert!(
        tail_lookup.status.success(),
        "{}",
        String::from_utf8_lossy(&tail_lookup.stderr)
    );
    let tail: Value = serde_json::from_slice(&tail_lookup.stdout).unwrap();
    assert!(tail["session"]["call"].is_null());
    assert!(tail["session"]["result"].is_null());
}

#[test]
fn call_id_lookup_supports_legacy_embedded_messages_and_tool_call_id_variants() {
    let project = tempfile::tempdir().unwrap();
    fs::create_dir_all(project.path().join("logs")).unwrap();
    fs::create_dir_all(project.path().join("adaptation/current")).unwrap();
    fs::write(
        project.path().join("logs/adaptation-20250101.jsonl"),
        format!(
            "{}\n",
            json!({
                "schemaVersion": 2,
                "runId": "run-legacy",
                "at": "2025-01-01T00:00:05Z",
                "turn": 1,
                "entry": {"operation": "run-start", "softwareVersion": "0.1.0", "buildGitHash": "fixture"}
            })
        ),
    )
    .unwrap();
    fs::write(
        project.path().join("adaptation/current/session.json"),
        json!({
            "messages": [
                {"role": "assistant", "tool_calls": [{"id": "legacy_7", "function": {"name": "run_engine_python", "arguments": "{\"script\":\"work/probe.py\"}"}}]},
                {"role": "tool", "tool_call_id": "legacy_7", "content": "probe-ok"}
            ]
        })
        .to_string(),
    )
    .unwrap();

    let script =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/analyze-adaptation-log.ps1");
    let output = Command::new("pwsh")
        .args(["-NoProfile", "-File"])
        .arg(script)
        .arg("-ProjectDirectory")
        .arg(project.path())
        .args(["-CallId", "legacy_7"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let parsed: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(parsed["session"]["historySource"], "legacy-messages");
    assert_eq!(parsed["session"]["call"]["name"], "run_engine_python");
    assert_eq!(parsed["session"]["result"]["contentPreview"], "probe-ok");
}
