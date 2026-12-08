//! Deterministic intelligent-adaptation replay regression tests executed through
//! the real `gamel10n_core::Application` recognition, resume, and repair entrypoints.
//!
//! Boundary:
//! - Replays minimal fixed model tool-call scripts against a local mock SSE server.
//! - Verifies host tool contracts, automatic diagnostics, compaction/resume evidence
//!   retention, scheduling, cancellation, error recovery, and text-ID stability.
//! - Does NOT call real LLM APIs and does NOT measure real model intelligence or real
//!   Token savings (use real-game A/B evaluation for model/prompt efficiency comparisons).
mod harness;

use std::{
    fs,
    path::Path,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use gamel10n_core::{
    Application, CoreError, ToolPaths,
    engine_tasks::{AdaptationObjective, RecognitionResult},
    settings::project_settings_keys,
};
use gamel10n_engines::{AdaptationStatus, EngineError, adaptation::SMALL_EXTRACTION_THRESHOLD};
use gamel10n_translation::files::hash_file;
use harness::{
    ReplayProtocol, ReplayScript, ReplayServer, assert_file_unchanged, configure_local_profile,
    open_replay_app, read_trace_events,
};
use serde_json::json;

fn build_synthetic_hnfn_xp3(tools: &ToolPaths, output: &Path, count: usize) {
    let script = r#"
import json, struct, sys, zlib
from pathlib import Path

out = Path(sys.argv[1])
count = int(sys.argv[2])
lines = [f"第{i:04d}話の台詞です。" for i in range(count)]
plain = json.dumps(lines, ensure_ascii=False).encode("utf-8")
adler = zlib.adler32(plain) & 0xffffffff
xored = plain.translate(bytes(i ^ 0x5A for i in range(256)))
packed = zlib.compress(xored)

def chunk(tag, body):
    return tag + struct.pack("<Q", len(body)) + body

data = bytearray(b"XP3\r\n \n\x1a\x8bg\x01" + struct.pack("<Q", 0x17) + bytes(13) + bytes(8))
seg_offset = len(data)
data.extend(packed)

real_name = "script/chapter01.dlg".encode("utf-16le")
hnfn = chunk(b"hnfn", struct.pack("<IH", adler, len(real_name) // 2) + real_name + b"\0\0")
alias = "a1b2c3d4e5f60718293a4b5c6d7e8f90".encode("utf-16le")
info = struct.pack("<IQQH", 0x80000000, len(plain), len(packed), len(alias) // 2) + alias + b"\0\0"
file_body = (
    chunk(b"time", struct.pack("<Q", 132000000000000000))
    + chunk(b"adlr", struct.pack("<I", adler))
    + chunk(b"segm", struct.pack("<IQQQ", 1, seg_offset, len(plain), len(packed)))
    + chunk(b"info", info)
)
raw_index = hnfn + chunk(b"File", file_body)
packed_index = zlib.compress(raw_index)
index_at = len(data)
data.extend(b"\x01" + struct.pack("<QQ", len(packed_index), len(raw_index)) + packed_index)
struct.pack_into("<Q", data, 32, index_at)
out.parent.mkdir(parents=True, exist_ok=True)
out.write_bytes(data)
"#;
    let status = Command::new(tools.python())
        .args(["-I", "-X", "utf8", "-c", script])
        .arg(output)
        .arg(count.to_string())
        .output()
        .expect("run python to generate synthetic hnfn XP3");
    assert!(
        status.status.success(),
        "synthetic hnfn XP3 generation failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn write_synthetic_rpl(game_dir: &Path, count: usize) -> std::path::PathBuf {
    fs::create_dir_all(game_dir).unwrap();
    let lines: Vec<String> = (0..count).map(|i| format!("物語{i:04}の台詞")).collect();
    let path = game_dir.join("story.rpl");
    fs::write(&path, serde_json::to_vec(&lines).unwrap()).unwrap();
    path
}

fn build_synthetic_parallel_scn_game(tools: &ToolPaths, game_dir: &Path, per_scene: usize) {
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let fixtures_dir = repo.join("crates/engines/tests/fixtures");
    let ref_zip = fixtures_dir.join("kirikiri-scn-reference-442ae2f.zip");
    let script = r#"
import struct, sys
from pathlib import Path

game = Path(sys.argv[1])
fixtures = Path(sys.argv[2])
ref_zip = Path(sys.argv[3])
per_scene = int(sys.argv[4])
sys.path.insert(0, str(fixtures))
sys.path.insert(0, str(ref_zip))
from kirikiri_scn_fixture import psb

key = 0x5A
game.mkdir(parents=True, exist_ok=True)
exe = bytearray(0x22000)
exe[0:4] = b"GHST"
exe[0x20000:0x20011] = b"REPLAY_SCN_KEY=5A"
(game / "GameHost.bin").write_bytes(bytes(exe))

def make_scene(name, tag):
    rows = []
    for i in range(per_scene):
        msg = f"{tag}第{i:03d}話の台詞です。"
        rows.append(["actor", [[None, msg, len(msg), msg, msg]], None, None, None])
    return psb({"name": name, "scenes": [{"title": f"{tag}タイトル", "texts": rows}]})

def write_pack(path, items):
    out = bytearray(b"PPK1" + struct.pack("<I", len(items)))
    for name, raw in items:
        nb = name.encode("utf-8")
        out.extend(struct.pack("<H", len(nb)))
        out.extend(nb)
        out.extend(struct.pack("<I", len(raw)))
        out.extend(bytes(b ^ key for b in raw))
    path.write_bytes(bytes(out))

write_pack(game / "data.psbpack", [
    ("scene_a.scn", make_scene("scene_a", "A")),
    ("scene_b.scn", make_scene("scene_b", "B")),
])
write_pack(game / "patch.psbpack", [
    ("scene_c.scn", make_scene("scene_c", "C")),
    ("scene_d.scn", make_scene("scene_d", "D")),
])
"#;
    let status = Command::new(tools.python())
        .args(["-I", "-X", "utf8", "-c", script])
        .arg(game_dir)
        .arg(&fixtures_dir)
        .arg(&ref_zip)
        .arg(per_scene.to_string())
        .output()
        .expect("run python to generate synthetic parallel SCN game");
    assert!(
        status.status.success(),
        "synthetic parallel SCN generation failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

async fn all_unit_ids(app: &Application, project_id: &str) -> Vec<(String, String)> {
    let mut page = app.text_page(project_id, "", 0, 500).await.unwrap();
    let total = page.total;
    let mut rows: Vec<(String, String)> = page
        .units
        .drain(..)
        .map(|u| (u.id, u.source_text))
        .collect();
    for offset in (500..total).step_by(500) {
        let next = app.text_page(project_id, "", offset, 500).await.unwrap();
        rows.extend(next.units.into_iter().map(|u| (u.id, u.source_text)));
    }
    assert_eq!(rows.len(), total);
    rows
}

#[tokio::test]
async fn replay_xp3_hnfn_first_recognition_uses_auto_diagnosis_and_reuses_without_model() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let xp3 = game.join("data.xp3");
    build_synthetic_hnfn_xp3(&tools, &xp3, SMALL_EXTRACTION_THRESHOLD);
    let original_hash = hash_file(&xp3).unwrap();

    let script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/xp3_hnfn_first_recognition.json"
    ));
    let mut server = ReplayServer::start(script.clone()).await;
    let data_dir = root.path().join("data");
    let app = open_replay_app(&data_dir, &tools, server.endpoint.clone(), script.protocol).await;
    let project = app.add_project(&game).await.unwrap();

    let recognition = app.recognize(&project.id).await.unwrap();
    let zero_script = ReplayScript {
        schema_version: 1,
        purpose: "Zero-model reuse check after activation".into(),
        protocol: ReplayProtocol::Responses,
        turns: vec![],
    };
    let transcript = server.swap_script(zero_script);
    transcript.assert_all_turns_consumed();

    let adapted = match recognition {
        RecognitionResult::Adapted(result) => result,
        other => panic!("expected intelligent adaptation activation, got {other:?}"),
    };
    assert_eq!(adapted.status, AdaptationStatus::Activated);
    assert!(adapted.adapter.is_some());
    assert_eq!(
        adapted.verification["units"].as_u64(),
        Some(SMALL_EXTRACTION_THRESHOLD as u64)
    );

    // Semantic assertion: automatic xp3-member-index hnfn layout evidence reached turn 1.
    let turn0_text = transcript.turn_text(0);
    assert!(
        turn0_text.contains("hnfn") && turn0_text.contains("auxiliary"),
        "automatic XP3 hnfn index diagnostics did not reach turn 1"
    );

    // Semantic assertion: xp3-hnfn CLI tool result reached turn 4 with structured metadata.
    let inspect_result = transcript
        .tool_result(4, "call_inspect")
        .expect("xp3-hnfn inspect result delivered to turn 4");
    assert_eq!(inspect_result["success"], true);
    assert!(
        inspect_result["stdout"]
            .as_str()
            .is_some_and(|out| out.contains("\"hnfnCount\":1") && out.contains(".dlg")),
        "unexpected xp3-hnfn stdout: {inspect_result}"
    );

    // Semantic assertion: wire-level prefix stays preserved across consecutive turns in the segment.
    transcript.assert_wire_prefix_preserved(0, 1);
    transcript.assert_wire_prefix_preserved(1, 2);
    transcript.assert_wire_prefix_preserved(2, 3);
    transcript.assert_wire_prefix_preserved(3, 4);
    transcript.assert_wire_prefix_preserved(4, 5);

    // Trace records local-preparation and Activated run-end.
    let trace = read_trace_events(&app.project_directory(&project.id).unwrap());
    assert!(
        trace
            .iter()
            .any(|e| e["entry"]["operation"] == "local-preparation")
    );
    assert!(
        trace
            .iter()
            .any(|e| e["entry"]["operation"] == "run-end" && e["entry"]["status"] == "Activated")
    );

    // Original game file stayed read-only; extracted library & patch roundtrip work end-to-end.
    assert_file_unchanged(&xp3, &original_hash);
    let units = all_unit_ids(&app, &project.id).await;
    assert_eq!(units.len(), SMALL_EXTRACTION_THRESHOLD);
    let (first_id, _) = units[0].clone();
    app.save_translation_edit(&project.id, &first_id, "第0000话中文译文。".into(), true)
        .await
        .unwrap();
    let patch_dir = app
        .generate_patch(&project.id, Some(vec![first_id.clone()]), false)
        .await
        .unwrap();
    assert!(patch_dir.join("files/data.xp3").is_file());
    assert_file_unchanged(&xp3, &original_hash);
    app.install_patch(&project.id).await.unwrap();
    assert_ne!(hash_file(&xp3).unwrap(), original_hash);
    app.restore_game(&project.id).await.unwrap();
    assert_file_unchanged(&xp3, &original_hash);

    // Second recognition reuses the activated package with zero model calls.
    assert!(matches!(
        app.recognize(&project.id).await.unwrap(),
        RecognitionResult::Extracted(SMALL_EXTRACTION_THRESHOLD)
    ));
    let reuse_transcript = server.finish().await;
    reuse_transcript.assert_all_turns_consumed();
}

#[tokio::test]
async fn replay_budget_exhaustion_compacts_context_and_resumes_to_activation() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let story = write_synthetic_rpl(&game, SMALL_EXTRACTION_THRESHOLD);
    let original_hash = hash_file(&story).unwrap();

    // Run 1: trigger compaction via retained readback pages + save checkpoint + exhaust budget.
    let run1_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/budget_resume_run1.json"
    ));
    let run2_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/budget_resume_run2.json"
    ));
    let mut server = ReplayServer::start(run1_script.clone()).await;
    let data_dir = root.path().join("data");
    let app = open_replay_app(
        &data_dir,
        &tools,
        server.endpoint.clone(),
        run1_script.protocol,
    )
    .await;
    let project = app.add_project(&game).await.unwrap();
    app.save_project_settings(
        &project.id,
        json!({ project_settings_keys::ADAPTATION_TOKEN_BUDGET: 200_000 }),
    )
    .await
    .unwrap();

    let run1 = app.adapt_project(&project.id, String::new()).await.unwrap();
    let run1_transcript = server.swap_script(run2_script);
    run1_transcript.assert_all_turns_consumed();
    assert_eq!(run1.status, AdaptationStatus::BudgetExhausted);

    // Semantic assertions on run 1: compaction fired and checkpoint survived into final turn.
    let project_dir = app.project_directory(&project.id).unwrap();
    let trace_after_run1 = read_trace_events(&project_dir);
    assert!(
        trace_after_run1
            .iter()
            .any(|e| e["entry"]["operation"] == "history-compacted"),
        "expected readback batches to trigger automatic history compaction; run1 tail:{}",
        run1_transcript.debug_tail()
    );
    let last_run1_text = run1_transcript.turn_text(run1_transcript.requests.len() - 1);
    assert!(
        last_run1_text.contains("CONFIRMED_FACT: story.rpl is a UTF-8 JSON string array"),
        "checkpoint summary did not survive compaction into final run-1 turn"
    );
    assert!(
        project_dir
            .join("adaptation/current/src/adapter.py")
            .is_file()
    );

    // Run 2: resume on the same endpoint (same modelIdentity) without losing src/ or checkpoint.
    let run2 = app.resume_adaptation(&project.id).await.unwrap();
    let run2_transcript = server.finish().await;
    run2_transcript.assert_all_turns_consumed();

    assert_eq!(run2.status, AdaptationStatus::Activated);
    assert_eq!(
        run2.verification["units"].as_u64(),
        Some(SMALL_EXTRACTION_THRESHOLD as u64)
    );
    let resumed_turn0 = run2_transcript.turn_text(0);
    assert!(
        resumed_turn0.contains("CONFIRMED_FACT: story.rpl is a UTF-8 JSON string array"),
        "resumed context lost prior checkpoint notes"
    );
    assert!(
        resumed_turn0.contains("src/adapter.py"),
        "resumed context lost persisted adapter source state"
    );
    assert_file_unchanged(&story, &original_hash);
    assert_eq!(
        all_unit_ids(&app, &project.id).await.len(),
        SMALL_EXTRACTION_THRESHOLD
    );
}

#[tokio::test]
async fn replay_repair_flow_activates_new_version_and_preserves_text_ids_and_translations() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let story = write_synthetic_rpl(&game, SMALL_EXTRACTION_THRESHOLD);
    let original_hash = hash_file(&story).unwrap();

    // Bootstrap an activated adapter using run1 + run2 replay fixtures on one endpoint.
    let data_dir = root.path().join("data");
    let run1_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/budget_resume_run1.json"
    ));
    let run2_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/budget_resume_run2.json"
    ));
    let repair_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/repair_preserves_ids.json"
    ));
    let mut server = ReplayServer::start(run1_script.clone()).await;
    let app = open_replay_app(
        &data_dir,
        &tools,
        server.endpoint.clone(),
        run1_script.protocol,
    )
    .await;
    let project = app.add_project(&game).await.unwrap();
    app.save_project_settings(
        &project.id,
        json!({ project_settings_keys::ADAPTATION_TOKEN_BUDGET: 200_000 }),
    )
    .await
    .unwrap();
    let r1 = app.adapt_project(&project.id, String::new()).await.unwrap();
    assert_eq!(r1.status, AdaptationStatus::BudgetExhausted);
    server.swap_script(run2_script).assert_all_turns_consumed();

    let r2 = app.resume_adaptation(&project.id).await.unwrap();
    let r2_transcript = server.swap_script(repair_script);
    r2_transcript.assert_all_turns_consumed();
    assert_eq!(r2.status, AdaptationStatus::Activated, "{:?}", r2.summary);
    let initial_version = app.open_project(&project.id).await.unwrap().extra["adapterVersion"]
        .as_str()
        .expect("activated initial version")
        .to_owned();

    // Record baseline text IDs and user translations (one reviewed, one unreviewed).
    let before_units = all_unit_ids(&app, &project.id).await;
    let id_first = before_units[0].0.clone();
    let id_mid = before_units[500].0.clone();
    app.save_translation_edit(&project.id, &id_first, "中文译文零号".into(), true)
        .await
        .unwrap();
    app.save_translation_edit(&project.id, &id_mid, "中文译文五百号".into(), false)
        .await
        .unwrap();

    // Run normal Core repair entrypoint on the same endpoint.
    let instruction = "请保留既有文本 ID，补充 UTF-8 编码保持提示。".to_owned();
    let repaired = app
        .adapt_with_issue(
            &project.id,
            instruction.clone(),
            Some(AdaptationObjective::Repair),
            None,
        )
        .await
        .unwrap();
    let repair_transcript = server.finish().await;
    repair_transcript.assert_all_turns_consumed();

    assert_eq!(repaired.status, AdaptationStatus::Activated);
    assert!(
        repair_transcript.turn_text(0).contains(&instruction),
        "repair user instruction did not reach turn 0"
    );
    let trace_after_repair = read_trace_events(&app.project_directory(&project.id).unwrap());
    assert!(
        trace_after_repair.iter().any(|e| {
            e["entry"]["operation"] == "host-step-end"
                && e["entry"]["step"] == "test_adapter"
                && e["entry"]["passed"] == true
        }),
        "expected host automatic test_adapter to execute and pass during repair"
    );
    let new_version = app.open_project(&project.id).await.unwrap().extra["adapterVersion"]
        .as_str()
        .expect("activated repaired version")
        .to_owned();
    assert_ne!(
        new_version, initial_version,
        "repair should publish a new adapter version"
    );

    // Every unit ID, saved translation, and review status must survive repair untouched.
    let after_units = all_unit_ids(&app, &project.id).await;
    assert_eq!(after_units, before_units);
    let row_first = app.workbench_row(&project.id, &id_first).await.unwrap();
    let row_mid = app.workbench_row(&project.id, &id_mid).await.unwrap();
    assert_eq!(row_first.text.as_deref(), Some("中文译文零号"));
    assert!(row_first.reviewed);
    assert_eq!(row_mid.text.as_deref(), Some("中文译文五百号"));
    assert!(!row_mid.reviewed);

    // Patch build after repair includes the preserved translations without touching original input.
    let patch_dir = app
        .generate_patch(&project.id, Some(vec![id_first, id_mid]), false)
        .await
        .unwrap();
    let patched_lines: Vec<String> =
        serde_json::from_slice(&fs::read(patch_dir.join("files/story.rpl")).unwrap()).unwrap();
    assert_eq!(patched_lines[0], "中文译文零号");
    assert_eq!(patched_lines[500], "中文译文五百号");
    assert_file_unchanged(&story, &original_hash);
}

#[tokio::test]
async fn replay_responses_invalid_tool_batch_retries_and_cancellation_leaves_clean_state() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let story = write_synthetic_rpl(&game, 8);
    let original_hash = hash_file(&story).unwrap();

    // Part A: malformed Responses function_call arguments recover via format-retry feedback.
    let retry_script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/responses_retry_and_blocker.json"
    ));
    let retry_server = ReplayServer::start(retry_script.clone()).await;
    let app = open_replay_app(
        &root.path().join("data-retry"),
        &tools,
        retry_server.endpoint.clone(),
        retry_script.protocol,
    )
    .await;
    let project = app.add_project(&game).await.unwrap();

    let result = app.adapt_project(&project.id, String::new()).await.unwrap();
    let transcript = retry_server.finish().await;
    transcript.assert_all_turns_consumed();
    assert_eq!(result.status, AdaptationStatus::Unsupported);
    let retry_prompt = transcript.turn_text(1);
    assert!(
        retry_prompt.contains("JSON")
            || retry_prompt.contains("参数")
            || retry_prompt.contains("格式"),
        "expected format-error retry feedback on turn 2, got: {retry_prompt}"
    );
    assert_file_unchanged(&story, &original_hash);

    // Part B: cancelling an in-flight adaptation stops cleanly and does not stick running=true.
    let cancel_script = ReplayScript {
        schema_version: 1,
        purpose: "In-flight cancellation boundary check".into(),
        protocol: ReplayProtocol::ChatCompletions,
        turns: vec![
            harness::ReplayTurn {
                calls: vec![harness::ReplayCall {
                    id: "call_stage_cancel".into(),
                    name: "stage_resources".into(),
                    arguments: Some(json!({"files": ["story.rpl"]})),
                    raw_arguments: None,
                }],
                ..Default::default()
            },
            harness::ReplayTurn {
                calls: vec![harness::ReplayCall {
                    id: "call_unreachable".into(),
                    name: "adapter_protocol".into(),
                    arguments: Some(json!({})),
                    raw_arguments: None,
                }],
                ..Default::default()
            },
        ],
    };
    let app_cancel = Arc::new(
        open_replay_app(
            &root.path().join("data-cancel"),
            &tools,
            "http://127.0.0.1:9/v1".into(),
            ReplayProtocol::ChatCompletions,
        )
        .await,
    );
    let cancel_project = app_cancel.add_project(&game).await.unwrap();
    let triggered = Arc::new(AtomicBool::new(false));
    let hook_app = Arc::clone(&app_cancel);
    let hook_pid = cancel_project.id.clone();
    let hook_flag = Arc::clone(&triggered);
    let hook_handle = tokio::runtime::Handle::current();
    let cancel_server = ReplayServer::start_with_hook(
        cancel_script,
        Some(Arc::new(move |turn, _| {
            if turn == 0 && !hook_flag.swap(true, Ordering::SeqCst) {
                let app_ref = Arc::clone(&hook_app);
                let pid = hook_pid.clone();
                hook_handle.spawn(async move {
                    app_ref.cancel(&pid).await;
                });
            }
        })),
    )
    .await;
    configure_local_profile(
        &app_cancel,
        cancel_server.endpoint.clone(),
        ReplayProtocol::ChatCompletions,
    )
    .await;

    let outcome = app_cancel
        .adapt_project(&cancel_project.id, String::new())
        .await;
    let cancel_transcript = cancel_server.finish().await;
    assert!(triggered.load(Ordering::SeqCst));
    assert!(
        cancel_transcript.requests.len() <= 1,
        "cancelled run must not proceed to turn 2 (saw {} requests)",
        cancel_transcript.requests.len()
    );
    match outcome {
        Err(CoreError::Engine(EngineError::Cancelled)) => {}
        Ok(res) if res.status == AdaptationStatus::Cancelled => {}
        other => panic!("expected cancelled outcome, got {other:?}"),
    }
    let task_state = app_cancel.task_state(&cancel_project.id).await;
    assert!(
        task_state.as_ref().is_none_or(|state| !state.running),
        "task state stuck running after cancel: {task_state:?}"
    );
    assert_file_unchanged(&story, &original_hash);
}

#[test]
fn replay_extractor_script_produces_valid_scripts_for_all_history_formats() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let repository = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = repository.join("scripts/extract-adaptation-replay.py");
    assert!(
        script.is_file(),
        "missing extractor script: {}",
        script.display()
    );

    // 1) Current session-history.jsonl format with Responses providerData + uncommitted tail.
    let project_resp = root.path().join("proj-responses");
    let cur_resp = project_resp.join("adaptation/current");
    fs::create_dir_all(&cur_resp).unwrap();
    let committed_lines = [
        json!({"role": "user", "content": "start"}).to_string(),
        json!({
            "role": "assistant",
            "providerData": [
                {"type": "reasoning", "id": "rs_secret", "encrypted_content": "MUST_NOT_APPEAR"},
                {"type": "function_call", "call_id": "c1", "name": "stage_resources", "arguments": "{\"files\":[\"data.xp3\"]}"}
            ]
        })
        .to_string(),
        json!({"role": "tool", "tool_call_id": "c1", "content": "{\"success\":true,\"huge\":\"DROP_ME\"}"}).to_string(),
        json!({
            "role": "assistant",
            "providerData": [
                {"type": "function_call", "call_id": "c2", "name": "finish", "arguments": "{\"summary\":\"done\"}"}
            ]
        })
        .to_string(),
    ];
    let committed = format!("{}\n", committed_lines.join("\n"));
    let uncommitted_tail = format!(
        "{}\n",
        json!({
            "role": "assistant",
            "providerData": [
                {"type": "function_call", "call_id": "c3_uncommitted", "name": "write_file", "arguments": "{\"path\":\"src/bad.py\"}"}
            ]
        })
    );
    fs::write(
        cur_resp.join("session-history.jsonl"),
        format!("{committed}{uncommitted_tail}"),
    )
    .unwrap();
    fs::write(
        cur_resp.join("session.json"),
        serde_json::to_vec(&json!({
            "historyStorage": {"bytes": committed.len(), "count": committed_lines.len()}
        }))
        .unwrap(),
    )
    .unwrap();

    let out_resp = root.path().join("extracted-responses.json");
    let status = Command::new(tools.python())
        .args(["-I", "-X", "utf8"])
        .arg(&script)
        .args(["--project"])
        .arg(&project_resp)
        .args([
            "--purpose",
            "Synthetic Responses extraction test",
            "--output",
        ])
        .arg(&out_resp)
        .output()
        .expect("run extract-adaptation-replay.py on Responses fixture");
    assert!(
        status.status.success(),
        "extractor failed: {}",
        String::from_utf8_lossy(&status.stderr)
    );
    let raw_resp = fs::read_to_string(&out_resp).unwrap();
    assert!(!raw_resp.contains("MUST_NOT_APPEAR"));
    assert!(!raw_resp.contains("DROP_ME"));
    assert!(!raw_resp.contains("c3_uncommitted"));
    let parsed_resp = ReplayScript::from_str(&raw_resp);
    assert_eq!(parsed_resp.protocol, ReplayProtocol::Responses);
    assert_eq!(parsed_resp.turns.len(), 2);
    assert_eq!(parsed_resp.turns[0].calls[0].name, "stage_resources");
    assert_eq!(parsed_resp.turns[1].calls[0].name, "finish");

    // 2) Legacy embedded session.json format with ChatCompletions tool_calls.
    let project_legacy = root.path().join("proj-legacy");
    let cur_legacy = project_legacy.join("adaptation/current");
    fs::create_dir_all(&cur_legacy).unwrap();
    fs::write(
        cur_legacy.join("session.json"),
        serde_json::to_vec(&json!({
            "messages": [
                {"role": "user", "content": "start"},
                {
                    "role": "assistant",
                    "tool_calls": [
                        {"id": "legacy_1", "type": "function", "function": {"name": "adapter_protocol", "arguments": "{}"}}
                    ]
                },
                {"role": "tool", "tool_call_id": "legacy_1", "content": "{\"success\":true}"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let out_legacy = root.path().join("extracted-legacy.json");
    let status2 = Command::new(tools.python())
        .args(["-I", "-X", "utf8"])
        .arg(&script)
        .args(["--project"])
        .arg(&project_legacy)
        .args([
            "--purpose",
            "Synthetic legacy ChatCompletions extraction test",
            "--output",
        ])
        .arg(&out_legacy)
        .output()
        .expect("run extract-adaptation-replay.py on legacy fixture");
    assert!(
        status2.status.success(),
        "legacy extractor failed: {}",
        String::from_utf8_lossy(&status2.stderr)
    );
    let parsed_legacy = ReplayScript::from_str(&fs::read_to_string(&out_legacy).unwrap());
    assert_eq!(parsed_legacy.protocol, ReplayProtocol::ChatCompletions);
    assert_eq!(parsed_legacy.turns.len(), 1);
    assert_eq!(parsed_legacy.turns[0].calls[0].name, "adapter_protocol");
}

#[tokio::test]
async fn replay_parallel_scn_auto_recommend_validation_context_and_probe_reads() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() || !tools.root.join("engine-tools/references").is_dir() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let per_scene = 250;
    let expected_units = 4 * (per_scene + 1); // 4 scenes x (1 title + 250 dialogue lines) = 1004
    build_synthetic_parallel_scn_game(&tools, &game, per_scene);

    let data_hash = hash_file(&game.join("data.psbpack")).unwrap();
    let patch_hash = hash_file(&game.join("patch.psbpack")).unwrap();
    let companion_hash = hash_file(&game.join("GameHost.bin")).unwrap();

    let script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/parallel_scn_auto_recommend.json"
    ));
    let server = ReplayServer::start(script.clone()).await;
    let app = open_replay_app(
        &root.path().join("data"),
        &tools,
        server.endpoint.clone(),
        script.protocol,
    )
    .await;
    let project = app.add_project(&game).await.unwrap();

    let recognition = app.recognize(&project.id).await.unwrap();
    let transcript = server.finish().await;
    transcript.assert_all_turns_consumed();

    let adapted = match recognition {
        RecognitionResult::Adapted(result) => result,
        other => panic!("expected intelligent adaptation activation, got {other:?}"),
    };
    assert_eq!(adapted.status, AdaptationStatus::Activated);
    assert_eq!(
        adapted.verification["units"].as_u64(),
        Some(expected_units as u64)
    );

    // Semantic assertion: builtinSamples auto-trialed kirikiri-scn-text and recommended kirikiri-scn-parallel.
    let probe_result = transcript
        .tool_result(2, "pscn_probe")
        .expect("probe tool result delivered to turn 2");
    assert_eq!(probe_result["success"], true);
    let trial = &probe_result["builtinSamples"]["trials"][0];
    assert_eq!(trial["format"], "kirikiri-scn-text", "{probe_result}");
    assert_eq!(trial["parseStatus"], "passed", "{probe_result}");
    assert_eq!(trial["roundtripStatus"], "passed", "{probe_result}");
    assert_eq!(trial["translationStatus"], "passed", "{probe_result}");
    assert_eq!(
        trial["recommendedComponents"][0]["id"], "kirikiri-scn-parallel",
        "expected kirikiri-scn-parallel recommendation in builtinSamples: {probe_result}"
    );

    // Semantic assertion: write_file(src/adapter.py, testArguments=...) registered verification recipe
    // and triggered automatic host test_adapter (including two-round probeReads, InterpreterPoolExecutor
    // subinterpreter execution, and validation-units context delivery).
    let write_result = transcript
        .tool_result(5, "pscn_write_adapter")
        .expect("write_file adapter result delivered to turn 5");
    assert_eq!(write_result["testArgumentsRegistered"], true);
    assert_eq!(write_result["verificationConfigured"], true);
    let trace = read_trace_events(&app.project_directory(&project.id).unwrap());
    let host_step = trace
        .iter()
        .find(|e| {
            e["entry"]["operation"] == "host-step-end"
                && e["entry"]["step"] == "test_adapter"
                && e["entry"]["passed"] == true
        })
        .expect("expected automatic host-step-end for test_adapter");
    assert_eq!(
        host_step["entry"]["result"]["units"].as_u64(),
        Some(expected_units as u64)
    );
    assert!(
        host_step["entry"]["result"]["fingerprintStats"]["discoveryReadFiles"]
            .as_u64()
            .is_some_and(|n| n >= 4),
        "expected bounded probeReads round to record >= 4 discovery reads: {host_step}"
    );

    // Verify deterministic cross-archive ordering after parallel subinterpreter extraction.
    let units = all_unit_ids(&app, &project.id).await;
    assert_eq!(units.len(), expected_units);
    assert!(units[0].0.starts_with("data.psbpack:scene_a.scn/"));
    assert!(
        units[per_scene + 1]
            .0
            .starts_with("data.psbpack:scene_b.scn/")
    );
    assert!(
        units[2 * (per_scene + 1)]
            .0
            .starts_with("patch.psbpack:scene_c.scn/")
    );
    assert!(
        units[3 * (per_scene + 1)]
            .0
            .starts_with("patch.psbpack:scene_d.scn/")
    );

    // Translate one unit in each archive to exercise parallel rebuild + standalone validate fallback (context=None).
    let id_in_data = units[1].0.clone();
    let id_in_patch = units[2 * (per_scene + 1) + 1].0.clone();
    app.save_translation_edit(&project.id, &id_in_data, "数据卷中文台词。".into(), true)
        .await
        .unwrap();
    app.save_translation_edit(&project.id, &id_in_patch, "补丁卷中文台词。".into(), true)
        .await
        .unwrap();
    let patch_dir = app
        .generate_patch(&project.id, Some(vec![id_in_data, id_in_patch]), false)
        .await
        .unwrap();
    assert!(patch_dir.join("files/data.psbpack").is_file());
    assert!(patch_dir.join("files/patch.psbpack").is_file());
    assert!(
        !patch_dir.join("files/GameHost.bin").exists(),
        "unchanged read-only companion file should not be packaged into patch"
    );
    assert_file_unchanged(&game.join("data.psbpack"), &data_hash);
    assert_file_unchanged(&game.join("patch.psbpack"), &patch_hash);
    assert_file_unchanged(&game.join("GameHost.bin"), &companion_hash);

    app.install_patch(&project.id).await.unwrap();
    assert_ne!(hash_file(&game.join("data.psbpack")).unwrap(), data_hash);
    assert_ne!(hash_file(&game.join("patch.psbpack")).unwrap(), patch_hash);
    assert_file_unchanged(&game.join("GameHost.bin"), &companion_hash);
    app.restore_game(&project.id).await.unwrap();
    assert_file_unchanged(&game.join("data.psbpack"), &data_hash);
    assert_file_unchanged(&game.join("patch.psbpack"), &patch_hash);
    assert_file_unchanged(&game.join("GameHost.bin"), &companion_hash);
}

#[tokio::test]
async fn replay_tool_batch_scheduling_and_empty_text_continuation() {
    let tools = ToolPaths::development();
    if !tools.python().is_file() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let game = root.path().join("game");
    let story = write_synthetic_rpl(&game, 8);
    let original_hash = hash_file(&story).unwrap();

    let script = ReplayScript::from_str(include_str!(
        "../fixtures/adaptation_replay/batch_scheduling_and_empty_turn.json"
    ));
    let server = ReplayServer::start(script.clone()).await;
    let app = open_replay_app(
        &root.path().join("data"),
        &tools,
        server.endpoint.clone(),
        script.protocol,
    )
    .await;
    let project = app.add_project(&game).await.unwrap();

    let result = app.adapt_project(&project.id, String::new()).await.unwrap();
    let transcript = server.finish().await;
    transcript.assert_all_turns_consumed();
    assert_eq!(result.status, AdaptationStatus::Unsupported);

    // Turn 1 read-only batch: item 1 fails, items 2 and 3 still execute and succeed.
    let bad_read = transcript
        .tool_result(1, "sched_bad_read")
        .expect("failed read result delivered to turn 1");
    assert_eq!(bad_read["success"], false);
    assert_eq!(
        transcript.tool_result(1, "sched_ok_list").unwrap()["success"],
        true
    );
    assert_eq!(
        transcript.tool_result(1, "sched_ok_proto").unwrap()["success"],
        true
    );

    // Turn 2 mixed read+stage batch rejected before executing either tool.
    let project_dir = app.project_directory(&project.id).unwrap();
    let trace = read_trace_events(&project_dir);
    assert!(
        trace
            .iter()
            .any(|e| e["entry"]["operation"] == "tool-batch-rejected"),
        "expected mixed batch to emit tool-batch-rejected"
    );
    assert_eq!(
        transcript.tool_result(2, "sched_mix_read").unwrap()["success"],
        false
    );
    assert_eq!(
        transcript.tool_result(2, "sched_mix_stage").unwrap()["success"],
        false
    );

    // Turn 3 sequential write batch: edit 1 fails, edit 2 must short-circuit and skip disk write.
    assert_eq!(
        transcript.tool_result(3, "sched_seq_fail").unwrap()["success"],
        false
    );
    let skipped = transcript
        .tool_result(3, "sched_seq_skip")
        .expect("skipped sequential write result delivered to turn 3");
    assert_eq!(skipped["success"], false);
    assert!(
        skipped["error"]
            .as_str()
            .is_some_and(|e| e.contains("前置操作失败")),
        "expected sequential short-circuit error, got {skipped}"
    );
    assert!(
        !project_dir
            .join("adaptation/current/work/should_not_exist.txt")
            .exists(),
        "skipped sequential write_file must not create workspace file"
    );

    // Turn 4 empty-tool text-only response receives host continuation nudge on turn 5.
    assert!(
        transcript
            .turn_text(4)
            .contains("全部工具定义均已提供，请直接选择下一项操作"),
        "expected host continuation prompt after empty-tool turn"
    );
    assert_file_unchanged(&story, &original_hash);
}
