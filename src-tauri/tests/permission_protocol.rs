//! End-to-end protocol test against the real hook HTTP server.
//!
//! Spins up `start_hook_server` on an ephemeral port, then drives the three
//! Claude-Code interactions that previously failed:
//!   1. AskUserQuestion (PermissionRequest) → answered with updatedInput.answers
//!   2. A normal tool (Bash) permission → allow / deny
//!   3. ExitPlanMode approval → full updatedInput required by Claude Code
//! and asserts the JSON returned to CC matches CC's PermissionRequest zod union.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use cc_remote_seamless_lib::build_permission_card;
use cc_remote_seamless_lib::hook::server::{
    start_hook_server, HookEvent, PermissionResponse, PermissionWaiters,
};
use tokio::sync::{mpsc, Mutex};

async fn boot() -> (u16, mpsc::UnboundedReceiver<HookEvent>, PermissionWaiters) {
    let (tx, rx) = mpsc::unbounded_channel();
    let waiters: PermissionWaiters = Arc::new(Mutex::new(HashMap::new()));
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener); // free it; server rebinds the same port immediately below

    let w = waiters.clone();
    tokio::spawn(async move {
        let _ = start_hook_server(port, tx, w).await;
    });

    // wait until /health responds
    let client = reqwest::Client::new();
    for _ in 0..50 {
        if client
            .get(format!("http://127.0.0.1:{}/health", port))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (port, rx, waiters)
}

/// Drain the event channel until we observe the request_id CC's hook created,
/// then resolve that waiter with `resp`. Mirrors what the engine/slash layer does.
async fn resolve_pending(
    waiters: &PermissionWaiters,
    resp_for: impl Fn(&serde_json::Value) -> PermissionResponse,
) {
    // The waiter is inserted synchronously inside the handler before it sends
    // the event, so a short spin is enough.
    for _ in 0..100 {
        let mut map = waiters.lock().await;
        if let Some(key) = map.keys().next().cloned() {
            let entry = map.remove(&key).unwrap();
            let resp = resp_for(&entry.input);
            let _ = entry.sender.send(resp);
            return;
        }
        drop(map);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no pending waiter appeared");
}

async fn permission_round_trip(
    payload: serde_json::Value,
    response: PermissionResponse,
) -> serde_json::Value {
    let (port, _rx, waiters) = boot().await;
    let resolver = tokio::spawn(async move {
        resolve_pending(&waiters, |_| response.clone()).await;
    });

    let response = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{}/permission", port))
        .json(&payload)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success());
    let body = response.json().await.unwrap();
    resolver.await.unwrap();
    body
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::test]
async fn unicode_plan_card_approval_returns_the_complete_original_input() {
    // Arrange: byte 150 falls inside a Chinese character, as in the real panic.
    let plan = format!("{}情{}", "a".repeat(149), "\n中文计划🙂".repeat(64));
    let input = serde_json::json!({ "plan": plan, "planFilePath": "/tmp/unicode-plan.md" });
    let payload = serde_json::json!({
        "session_id": "unicode-plan", "tool_name": "ExitPlanMode", "tool_input": input
    });
    let (port, mut events, waiters) = tokio::time::timeout(REQUEST_TIMEOUT, boot())
        .await.expect("hook server did not start");
    let request = tokio::spawn(async move {
        reqwest::Client::builder().timeout(REQUEST_TIMEOUT).build().unwrap()
            .post(format!("http://127.0.0.1:{}/permission", port))
            .json(&payload).send().await.unwrap()
            .error_for_status().unwrap().json::<serde_json::Value>().await.unwrap()
    });

    // Act: present the actual hook event before approving its exact waiter.
    let event = tokio::time::timeout(REQUEST_TIMEOUT, events.recv())
        .await.expect("permission event timed out").expect("hook event channel closed");
    let HookEvent::PermissionRequest { tool, input: card_input, request_id, .. } = event else {
        panic!("expected a permission request");
    };
    let card = build_permission_card(&tool, &card_input, false);
    assert_eq!(card["header"]["title"]["content"], "Permission Request: ExitPlanMode");
    assert_eq!(card["elements"][0]["content"], format!(
        "**plan:** {}...\n**planFilePath:** /tmp/unicode-plan.md", "a".repeat(149)
    ));
    let entry = waiters.lock().await.remove(&request_id).expect("request waiter missing");
    entry.sender.send(PermissionResponse::allow()).expect("approval receiver closed");
    let body = tokio::time::timeout(REQUEST_TIMEOUT, request)
        .await.expect("approval HTTP request timed out").expect("request task failed");

    // Assert: the card preview never replaces or truncates the approved input.
    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "allow", "updatedInput": input
    }));
}

#[test]
fn permission_cards_keep_byte_budgets_and_valid_unicode_previews() {
    const COMMAND_BYTES: usize = 300;
    const CONTENT_BYTES: usize = 200;
    const FIELD_BYTES: usize = 150;
    let cases = [
        ("Bash", "command", COMMAND_BYTES, "**Command**\n```\n", "\n```"),
        ("Write", "content", CONTENT_BYTES, "**Content**\n```\n", "\n```"),
        ("Read", "content", CONTENT_BYTES, "**Content**\n```\n", "\n```"),
        ("Edit", "old_string", FIELD_BYTES, "**Replace**\n```\n", "\n```"),
        ("Edit", "new_string", FIELD_BYTES, "**With**\n```\n", "\n```"),
        ("ExitPlanMode", "plan", FIELD_BYTES, "**plan:** ", ""),
    ];
    for (tool, field, budget, before, after) in cases {
        // Arrange: independent expected prefixes for unchanged and crossing cases.
        let exact = "a".repeat(budget);
        let prefix = "a".repeat(budget - 1);
        let fixtures = [
            (String::new(), String::new()),
            ("中文🙂".to_string(), "中文🙂".to_string()),
            (exact.clone(), exact.clone()),
            (format!("{}z", exact), format!("{}...", exact)),
            (format!("{}情tail", prefix), format!("{}...", prefix)),
            (format!("{}🙂tail", prefix), format!("{}...", prefix)),
        ];
        for (text, preview) in fixtures {
            let input = serde_json::json!({ (field): text }).to_string();
            // Act: render the production card, not the private truncation helper.
            let card = build_permission_card(tool, &input, false);
            // Assert: the rendered prefix and existing formatting stay intact.
            assert_eq!(card["elements"][0]["content"], format!("{}{}{}", before, preview, after),
                "tool={} input={}", tool, input);
        }
    }
}

#[test]
fn permission_card_fallback_keeps_unicode_safe_text() {
    let prefix = "a".repeat(299);
    let card = build_permission_card("UnknownTool", &format!("{}🙂tail", prefix), false);
    assert_eq!(card["elements"][0]["content"], format!("{}...", prefix));
}

#[tokio::test]
async fn exit_plan_mode_allow_returns_the_complete_original_input() {
    // Arrange: a synthetic plan larger than the popup's display truncation.
    const PLAN_SECTION_REPETITIONS: usize = 64;
    let input = serde_json::json!({
        "plan": "# Plan\n修复权限响应并验证。\n".repeat(PLAN_SECTION_REPETITIONS),
        "planFilePath": "/tmp/permission-fixture-plan.md"
    });
    let payload = serde_json::json!({
        "session_id": "plan-approval",
        "hook_event_name": "PermissionRequest",
        "permission_mode": "plan",
        "tool_name": "ExitPlanMode",
        "tool_input": input
    });

    // Act: the popup and IM both send a bare allow through the waiter.
    let body = permission_round_trip(payload, PermissionResponse::allow()).await;

    // Assert: interactive tools cannot complete approval without updatedInput.
    assert_eq!(body, serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PermissionRequest",
            "decision": { "behavior": "allow", "updatedInput": input }
        }
    }));
}

#[tokio::test]
async fn exit_plan_mode_allow_preserves_empty_input() {
    let payload = serde_json::json!({
        "session_id": "plan-empty",
        "tool_name": "ExitPlanMode",
        "tool_input": {}
    });

    let body = permission_round_trip(payload, PermissionResponse::allow()).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "allow", "updatedInput": {}
    }));
}

#[tokio::test]
async fn exit_plan_mode_allow_supports_camel_case_payload_fields() {
    let payload = serde_json::json!({
        "sessionId": "plan-camel-case",
        "toolName": "ExitPlanMode",
        "toolInput": { "plan": "# Camel-case plan" }
    });

    let body = permission_round_trip(payload, PermissionResponse::allow()).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "allow", "updatedInput": { "plan": "# Camel-case plan" }
    }));
}

#[tokio::test]
async fn exit_plan_mode_allow_keeps_explicit_input_and_permission_updates() {
    let payload = serde_json::json!({
        "session_id": "plan-edited",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "# Original plan" }
    });
    let input = serde_json::json!({ "plan": "# User-edited plan" });
    let permissions = vec![serde_json::json!({
        "type": "setMode", "mode": "acceptEdits", "destination": "session"
    })];
    let response = PermissionResponse::allow_with(Some(input), Some(permissions));

    let body = permission_round_trip(payload, response).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "allow",
        "updatedInput": { "plan": "# User-edited plan" },
        "updatedPermissions": [{
            "type": "setMode", "mode": "acceptEdits", "destination": "session"
        }]
    }));
}

#[tokio::test]
async fn exit_plan_mode_allow_always_keeps_permission_updates_when_echoing_input() {
    let payload = serde_json::json!({
        "session_id": "plan-always",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "# Approved plan" }
    });
    let permissions = vec![serde_json::json!({
        "type": "setMode", "mode": "acceptEdits", "destination": "session"
    })];
    let response = PermissionResponse::allow_with(None, Some(permissions));

    let body = permission_round_trip(payload, response).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "allow", "updatedInput": { "plan": "# Approved plan" },
        "updatedPermissions": [{
            "type": "setMode", "mode": "acceptEdits", "destination": "session"
        }]
    }));
}

#[tokio::test]
async fn exit_plan_mode_deny_does_not_return_plan_input() {
    let payload = serde_json::json!({
        "session_id": "plan-denied",
        "tool_name": "ExitPlanMode",
        "tool_input": { "plan": "# Rejected plan" }
    });

    let body = permission_round_trip(payload, PermissionResponse::deny("Revise the plan")).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({
        "behavior": "deny", "message": "Revise the plan"
    }));
}

#[tokio::test]
async fn ask_user_question_bare_allow_does_not_synthesize_answers() {
    let payload = serde_json::json!({
        "session_id": "question-unanswered",
        "tool_name": "AskUserQuestion",
        "tool_input": { "questions": [{ "question": "Choose?" }] }
    });

    let body = permission_round_trip(payload, PermissionResponse::allow()).await;

    assert_eq!(body["hookSpecificOutput"]["decision"], serde_json::json!({ "behavior": "allow" }));
}

#[tokio::test]
async fn ask_user_question_answer_round_trip() {
    let (port, _rx, waiters) = boot().await;
    let client = reqwest::Client::new();

    let payload = serde_json::json!({
        "session_id": "sess-1",
        "hook_event_name": "PermissionRequest",
        "tool_name": "AskUserQuestion",
        "tool_input": {
            "questions": [{
                "header": "方向",
                "question": "选哪个方向?",
                "multiSelect": false,
                "options": [
                    {"label": "补序列图", "description": "d1"},
                    {"label": "补测试章节", "description": "d2"},
                    {"label": "校对与纠错", "description": "d3"}
                ]
            }]
        }
    });

    // Resolver task: pretend the user picked option 3 via /answer, i.e. send
    // allow + updatedInput = { questions, answers: { question: label } }.
    // updatedInput must satisfy AskUserQuestion's input schema, so it echoes
    // back the original `questions` array alongside the answers.
    let w = waiters.clone();
    let resolver = tokio::spawn(async move {
        resolve_pending(&w, |input| {
            let questions = input["questions"].clone();
            let q = input["questions"][0]["question"].as_str().unwrap();
            let label = input["questions"][0]["options"][2]["label"].as_str().unwrap();
            PermissionResponse::allow_with(
                Some(serde_json::json!({ "questions": questions, "answers": { q: label } })),
                None,
            )
        })
        .await;
    });

    let body: serde_json::Value = client
        .post(format!("http://127.0.0.1:{}/permission", port))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    resolver.await.unwrap();

    assert_eq!(
        body,
        serde_json::json!({
            "hookSpecificOutput": {
                "hookEventName": "PermissionRequest",
                "decision": {
                    "behavior": "allow",
                    "updatedInput": {
                        "questions": [{
                            "header": "方向",
                            "question": "选哪个方向?",
                            "multiSelect": false,
                            "options": [
                                {"label": "补序列图", "description": "d1"},
                                {"label": "补测试章节", "description": "d2"},
                                {"label": "校对与纠错", "description": "d3"}
                            ]
                        }],
                        "answers": { "选哪个方向?": "校对与纠错" }
                    }
                }
            }
        }),
        "AskUserQuestion answer must come back as decision.updatedInput with questions + answers"
    );
}

#[tokio::test]
async fn bash_permission_allow_round_trip() {
    let (port, _rx, waiters) = boot().await;
    let client = reqwest::Client::new();

    let payload = serde_json::json!({
        "session_id": "sess-2",
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": { "command": "ls" }
    });

    let w = waiters.clone();
    let resolver = tokio::spawn(async move {
        resolve_pending(&w, |_| PermissionResponse::allow()).await;
    });

    let body: serde_json::Value = client
        .post(format!("http://127.0.0.1:{}/permission", port))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    resolver.await.unwrap();

    assert_eq!(
        body["hookSpecificOutput"]["decision"],
        serde_json::json!({ "behavior": "allow" }),
        "allow must serialize as a bare behavior with no message/updatedInput"
    );
}

#[tokio::test]
async fn bash_permission_deny_round_trip() {
    let (port, _rx, waiters) = boot().await;
    let client = reqwest::Client::new();

    let payload = serde_json::json!({
        "session_id": "sess-3",
        "hook_event_name": "PermissionRequest",
        "tool_name": "Bash",
        "tool_input": { "command": "rm -rf /" }
    });

    let w = waiters.clone();
    let resolver = tokio::spawn(async move {
        resolve_pending(&w, |_| PermissionResponse::deny("Denied by user")).await;
    });

    let body: serde_json::Value = client
        .post(format!("http://127.0.0.1:{}/permission", port))
        .json(&payload)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    resolver.await.unwrap();

    assert_eq!(
        body["hookSpecificOutput"]["decision"],
        serde_json::json!({ "behavior": "deny", "message": "Denied by user" }),
        "deny must carry message and no updatedInput"
    );
}
