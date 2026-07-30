//! What to answer when nobody answers.
//!
//! A clarification request that nobody attends to used to come back as
//! `deny("Timeout")`, so a user who walked away for ten minutes returned to a
//! task that had been refused rather than finished. Instead we answer with the
//! request's own default — the first option of every question, or a plain allow
//! for tools that only offer allow/deny.
//!
//! This is a delayed auto-approve, so every use is announced over IM by the
//! caller: see `HookEvent::PermissionTimedOut`.

use std::collections::HashMap;

use serde_json::Value;

use super::server::PermissionResponse;

/// The response to send when a request times out.
///
/// For AskUserQuestion-shaped input (an `questions` array) every unanswered
/// question is filled with its first option; answers already collected over IM
/// via `/answer QN ...` win over the default. Anything else is allowed as-is.
pub fn default_response(
    input: &Value,
    pending_answers: &HashMap<String, String>,
) -> PermissionResponse {
    let Some(questions) = questions_of(input) else {
        return PermissionResponse::allow();
    };

    let mut answers = serde_json::Map::new();
    // Answers are keyed by question text. This assumes each question's text is
    // unique within the prompt; if two questions share the same text, the second
    // answer overwrites the first. This constraint is inherited from
    // PermissionWaiterEntry.pending_answers and engine/slash.rs's answer_question,
    // which key answers the same way, so it is a system-wide property.
    for q in questions {
        let Some(text) = q.get("question").and_then(|v| v.as_str()) else {
            continue;
        };
        // An answer the user already gave outranks the default.
        if let Some(given) = pending_answers.get(text) {
            answers.insert(text.to_string(), Value::String(given.clone()));
            continue;
        }
        // Multi-select questions take only the first option too: ticking every
        // box would be making a pile of decisions on the user's behalf.
        if let Some(label) = first_option_label(q) {
            answers.insert(text.to_string(), Value::String(label));
        }
    }

    // `questions` must be echoed back: AskUserQuestion's input schema requires
    // it, and CC rejects the whole override with a schema error without it.
    let updated_input = serde_json::json!({
        "questions": questions,
        "answers": Value::Object(answers),
    });
    PermissionResponse::allow_with(Some(updated_input), None)
}

/// One line describing what the default did, for the IM timeout notice.
pub fn describe(input: &Value) -> String {
    match questions_of(input) {
        Some(questions) => format!("已按默认选项回答 {} 个问题", questions.len()),
        None => "已按默认放行".to_string(),
    }
}

/// The non-empty `questions` array, if this input is AskUserQuestion-shaped.
fn questions_of(input: &Value) -> Option<&[Value]> {
    input
        .get("questions")
        .and_then(|v| v.as_array())
        .filter(|q| !q.is_empty())
        .map(|v| &**v)
}

/// Label of a question's first option, when it has one.
fn first_option_label(question: &Value) -> Option<String> {
    question
        .get("options")
        .and_then(|v| v.as_array())
        .and_then(|opts| opts.first())
        .and_then(|o| o.get("label"))
        .and_then(|l| l.as_str())
        .map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn single_question() -> serde_json::Value {
        json!({
            "questions": [{
                "header": "方向",
                "question": "选哪个方向?",
                "multiSelect": false,
                "options": [
                    {"label": "补序列图", "description": "d1"},
                    {"label": "补测试章节", "description": "d2"}
                ]
            }]
        })
    }

    fn two_questions() -> serde_json::Value {
        json!({
            "questions": [
                {
                    "question": "Q1?",
                    "multiSelect": false,
                    "options": [{"label": "A1"}, {"label": "A2"}]
                },
                {
                    "question": "Q2?",
                    "multiSelect": true,
                    "options": [{"label": "B1"}, {"label": "B2"}]
                }
            ]
        })
    }

    /// 从 Allow 响应里取出 updatedInput.answers，断言用。
    fn answers_of(resp: &PermissionResponse) -> serde_json::Value {
        match resp {
            PermissionResponse::Allow { updated_input: Some(i), .. } => {
                i.get("answers").cloned().expect("updatedInput must carry answers")
            }
            other => panic!("expected Allow with updatedInput, got {:?}", other),
        }
    }

    #[test]
    fn single_question_picks_the_first_option() {
        let resp = default_response(&single_question(), &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"选哪个方向?": "补序列图"}));
    }

    #[test]
    fn every_question_gets_its_own_first_option() {
        let resp = default_response(&two_questions(), &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"Q1?": "A1", "Q2?": "B1"}));
    }

    #[test]
    fn a_multi_select_question_still_takes_only_the_first_option() {
        // 多选题默认不能勾满，那等于替用户做了一堆决定
        let resp = default_response(&two_questions(), &HashMap::new());
        assert_eq!(answers_of(&resp).get("Q2?").unwrap(), &json!("B1"));
    }

    #[test]
    fn answers_already_given_over_im_are_preserved() {
        // 用户已经 /answer Q1 2 回答过的题，超时不能把它改回第一项
        let mut pending = HashMap::new();
        pending.insert("Q1?".to_string(), "A2".to_string());

        let resp = default_response(&two_questions(), &pending);

        assert_eq!(answers_of(&resp), json!({"Q1?": "A2", "Q2?": "B1"}));
    }

    #[test]
    fn the_original_questions_array_is_echoed_back() {
        // AskUserQuestion 的 input schema 要求 questions；缺了 CC 会以 schema
        // 错误拒绝整个 override（既有 answer_question 已踩过此坑）
        let input = single_question();
        let resp = default_response(&input, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input: Some(i), .. } => {
                assert_eq!(i.get("questions").unwrap(), input.get("questions").unwrap());
            }
            other => panic!("expected Allow, got {:?}", other),
        }
    }

    #[test]
    fn a_question_without_options_is_skipped() {
        let input = json!({
            "questions": [
                {"question": "有选项?", "options": [{"label": "OK"}]},
                {"question": "没选项?", "options": []},
                {"question": "缺字段?"}
            ]
        });
        let resp = default_response(&input, &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"有选项?": "OK"}));
    }

    #[test]
    fn a_non_question_tool_is_allowed_without_updated_input() {
        // Bash / Write / Edit 没有选项，"第一个选项"就是放行
        let input = json!({"command": "ls -la"});
        let resp = default_response(&input, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, updated_permissions } => {
                assert!(updated_input.is_none());
                assert!(updated_permissions.is_none());
            }
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn an_empty_questions_array_is_treated_as_a_plain_allow() {
        let resp = default_response(&json!({"questions": []}), &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, .. } => assert!(updated_input.is_none()),
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn a_null_input_is_treated_as_a_plain_allow() {
        // Elicitation 在缺 tool_input 时会传 Value::Null
        let resp = default_response(&serde_json::Value::Null, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, .. } => assert!(updated_input.is_none()),
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn questions_present_but_not_an_array_yields_bare_allow() {
        // If a malformed input has a "questions" field that is not an array,
        // questions_of returns None and we allow without updatedInput.
        // Matters: catches schema violations early rather than crashing.
        let input = json!({"questions": "oops"});
        let resp = default_response(&input, &HashMap::new());
        match resp {
            PermissionResponse::Allow { updated_input, .. } => assert!(updated_input.is_none()),
            other => panic!("expected bare Allow, got {:?}", other),
        }
    }

    #[test]
    fn question_with_empty_options_array_is_skipped() {
        // A question with an "options" array that exists but is empty (no first option)
        // is skipped and has no entry in the answers map.
        // Matters: empty options is degenerate; we should not force an answer.
        let input = json!({
            "questions": [{
                "question": "Q1?",
                "options": [{"label": "A"}]
            }, {
                "question": "Q2?",
                "options": []
            }]
        });
        let resp = default_response(&input, &HashMap::new());
        assert_eq!(answers_of(&resp), json!({"Q1?": "A"}));
    }

    #[test]
    fn question_with_option_missing_label_field_is_skipped() {
        // A question whose first option object exists but lacks a "label" field
        // is skipped and has no entry in answers.
        // Matters: malformed options should not crash; we skip them gracefully.
        let input = json!({
            "questions": [{
                "question": "Q1?",
                "options": [{"value": "v1"}]
            }]
        });
        let resp = default_response(&input, &HashMap::new());
        assert_eq!(answers_of(&resp), json!({}));
    }

    #[test]
    fn pending_answer_key_matching_no_question_is_silently_ignored() {
        // A pending_answers entry keyed by question text that does not match any
        // question in the prompt is silently dropped.
        // Matters: stale answers from a previous prompt don't leak into new prompts.
        let mut pending = HashMap::new();
        pending.insert("orphan?".to_string(), "answer_value".to_string());

        let resp = default_response(&two_questions(), &pending);
        // Only the real questions' defaults are in the map; "orphan?" does not appear.
        assert_eq!(answers_of(&resp), json!({"Q1?": "A1", "Q2?": "B1"}));
    }

    #[test]
    fn describe_names_the_questions_it_answered() {
        let input = single_question();
        assert_eq!(describe(&input), "已按默认选项回答 1 个问题");
    }

    #[test]
    fn describe_reports_a_plain_allow() {
        assert_eq!(describe(&json!({"command": "ls"})), "已按默认放行");
    }
}
