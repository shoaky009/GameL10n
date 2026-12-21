//! Questions and answers for a paused adaptation, scoped to the current project view.
use crate::view::{AdaptationQuestionOption, App, MainWindow, QuestionType};
use gamel10n_core::CoreError;
use gamel10n_engines::adaptation::blocker_prompt;
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

pub struct Question {
    prompt: SharedString,
    kind: QuestionType,
    required: bool,
    options: Vec<AdaptationQuestionOption>,
}

impl Question {
    pub fn from_blocker(blocker: &Value) -> Option<Self> {
        let prompt = blocker_prompt(blocker)?;
        let question = &blocker["question"];
        let kind = match question["type"].as_str() {
            Some("single") => QuestionType::Single,
            Some("multiple") => QuestionType::Multiple,
            _ => QuestionType::Text,
        };
        let options = question["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|option| {
                Some(AdaptationQuestionOption {
                    id: option["id"].as_str()?.into(),
                    label: option["label"].as_str()?.into(),
                    selected: false,
                })
            })
            .collect();
        Some(Self {
            prompt: prompt.into(),
            kind,
            required: question["required"].as_bool().unwrap_or(true),
            options,
        })
    }

    fn is_current(&self, app: &App) -> bool {
        let options = app.get_adaptation_question_options();
        app.get_adaptation_question() == self.prompt
            && app.get_adaptation_question_type() == self.kind
            && app.get_adaptation_question_required() == self.required
            && options.row_count() == self.options.len()
            && options
                .iter()
                .zip(&self.options)
                .all(|(current, next)| current.id == next.id && current.label == next.label)
    }

    pub fn apply(question: Option<Self>, app: &App) {
        let Some(question) = question else {
            app.set_adaptation_question(Default::default());
            app.set_adaptation_question_type(QuestionType::Text);
            app.set_adaptation_question_options(Default::default());
            app.set_adaptation_question_required(true);
            app.set_adaptation_answer(Default::default());
            return;
        };
        if !question.prompt.is_empty() && question.is_current(app) {
            return;
        }
        app.set_adaptation_answer(Default::default());
        app.set_adaptation_question_type(question.kind);
        app.set_adaptation_question_required(question.required);
        app.set_adaptation_question_options(ModelRc::new(VecModel::from(question.options)));
        app.set_adaptation_question(question.prompt);
    }
}

pub fn install_callbacks(ui: &MainWindow) {
    let window = ui.as_weak();
    ui.global::<App>()
        .on_select_adaptation_option(move |index| {
            let Some(ui) = window.upgrade() else {
                return;
            };
            let app = ui.global::<App>();
            let options = app.get_adaptation_question_options();
            let Ok(index) = usize::try_from(index) else {
                return;
            };
            if index < options.row_count() {
                select_one(&options, index);
            }
        });
}

fn select_one(options: &ModelRc<AdaptationQuestionOption>, selected: usize) {
    for (index, mut option) in options.iter().enumerate() {
        let checked = selected == index;
        if option.selected != checked {
            option.selected = checked;
            options.set_row_data(index, option);
        }
    }
}

#[derive(Clone)]
pub struct Answer {
    prompt: SharedString,
    kind: QuestionType,
    required: bool,
    selected: Vec<SharedString>,
    note: SharedString,
}

impl Answer {
    pub fn capture(app: &App) -> Self {
        Self {
            prompt: app.get_adaptation_question(),
            kind: app.get_adaptation_question_type(),
            required: app.get_adaptation_question_required(),
            selected: app
                .get_adaptation_question_options()
                .iter()
                .filter(|option| option.selected)
                .map(|option| option.label)
                .collect(),
            note: app.get_adaptation_answer(),
        }
    }

    pub fn instruction(&self) -> Result<String, CoreError> {
        let note = self.note.trim();
        if self.kind == QuestionType::Text {
            return match (note.is_empty(), self.required) {
                (false, _) => Ok(note.to_owned()),
                (true, false) => Ok("用户未补充其他信息。".into()),
                (true, true) => Err(CoreError::InvalidData("请先填写补充信息。".into())),
            };
        }
        if self.required && self.selected.is_empty() {
            let reason = if self.kind == QuestionType::Single {
                "请选择一个选项后再继续。"
            } else {
                "至少选择一个选项后再继续。"
            };
            return Err(CoreError::InvalidData(reason.into()));
        }
        let mut answer = format!("针对“{}”的回答：", self.prompt.trim());
        if self.selected.is_empty() {
            answer.push_str("\n- 未选择任何选项");
        }
        for label in &self.selected {
            answer.push_str("\n- ");
            answer.push_str(label);
        }
        if !note.is_empty() {
            answer.push_str("\n补充说明：");
            answer.push_str(note);
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognition_ui::{RecognitionView, clear};
    use serde_json::json;
    use std::collections::BTreeMap;

    fn show_question(app: &App, blocker: &Value) {
        let result = json!({"status":"WaitingForUser","blocker":blocker});
        RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &result).apply(app, true);
    }

    fn choice_question(kind: &str) -> Value {
        json!({
            "kind":"needs_input",
            "question":{
                "type":kind, "prompt":"出现了什么？",
                "options":[{"id":"a","label":"原文"},{"id":"b","label":"译文"}]
            }
        })
    }

    #[test]
    fn a_question_can_be_answered_with_or_without_existing_extraction() {
        use i_slint_backend_testing::ElementHandle;
        use std::{cell::RefCell, rc::Rc, time::Duration};

        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        install_callbacks(&ui);
        let app = ui.global::<App>();
        app.set_ready(true);
        app.set_project_id("fixture".into());
        app.set_page(crate::ui_contract::page::PROJECT);
        app.set_tab(crate::ui_contract::project_tab::RECOGNITION);
        let actions = Rc::new(RefCell::new(Vec::<String>::new()));
        let recorded = actions.clone();
        app.on_action(move |name, _| {
            recorded.borrow_mut().push(name.to_string());
        });
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1420, 900));
        let result = json!({"status":"WaitingForUser","blocker":choice_question("single")});
        for (units, pending, ready) in [(12, false, true), (12, true, false), (0, false, false)] {
            let extra = BTreeMap::from([(
                "analysis".into(),
                json!({"unitCount":units, "coveragePending":pending}),
            )]);
            let view = || RecognitionView::new(&extra, None, &Value::Null, &result);
            view().apply(&app, true);
            assert_eq!(app.get_recognition_ready(), ready);
            assert!(app.get_adaptation_awaiting_input());
            // Slint requires compiler debug info to inspect the live widget tree.
            if option_env!("SLINT_EMIT_DEBUG_INFO").is_some() {
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
                let find = |text| ElementHandle::find_by_accessible_label(&ui, text).next();
                assert!(find("继续智能识别").is_none());
                let option = find("译文").expect("visible answer option");
                option.invoke_accessible_default_action();
                assert!(Answer::capture(&app).instruction().unwrap().contains("译文"));
                let submit = find("提交并继续").expect("visible submit button");
                let stop = find("停止适配").expect("visible stop button");
                let before = actions.borrow().len();
                app.set_busy(true);
                submit.invoke_accessible_default_action();
                stop.invoke_accessible_default_action();
                assert_eq!(actions.borrow().len(), before);
                app.set_busy(false);
                submit.invoke_accessible_default_action();
                stop.invoke_accessible_default_action();
                assert_eq!(
                    &actions.borrow()[before..],
                    ["adaptation-answer", "stop-adaptation"]
                );
                // When paused without an active question, resume and stop stay pinned above
                // any previous adaptation result or failure report.
                let paused = json!({
                    "status":"Cancelled",
                    "summary":"任务已取消，现有进度已保留。"
                });
                let paused_state = gamel10n_core::TaskState {
                    patch_failure_unit_ids: Vec::new(),
                    project_id: "fixture".into(),
                    operation: gamel10n_core::task_op::ADAPT.into(),
                    running: false,
                    succeeded: None,
                    message: "任务已暂停".into(),
                };
                RecognitionView::new(&extra, Some(&paused_state), &Value::Null, &paused)
                    .apply(&app, true);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
                let resume = find("继续智能识别").expect("visible resume button");
                let stop = find("停止适配").expect("visible stop button");
                assert!(find("提交并继续").is_none());
                if !ready {
                    let previous = find("上次适配结果").expect("previous result caption");
                    let resume_bottom = resume.absolute_position().y + resume.size().height;
                    let stop_bottom = stop.absolute_position().y + stop.size().height;
                    assert!(
                        resume_bottom <= previous.absolute_position().y,
                        "resume button should stay above 上次适配结果"
                    );
                    assert!(
                        stop_bottom <= previous.absolute_position().y,
                        "stop button should stay above 上次适配结果"
                    );
                    assert!(
                        previous.absolute_position().y - resume_bottom < 40.0,
                        "status card with resume bar should stay compact above report (gap={})",
                        previous.absolute_position().y - resume_bottom
                    );
                }

                view().apply(&app, false);
                i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(100));
                assert!(find("提交并继续").is_none());
                assert!(find("停止适配").is_none());
            }
        }
    }

    #[test]
    fn only_a_resumable_waiting_result_keeps_a_question_and_its_draft() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let app = ui.global::<App>();
        let blocker = choice_question("multiple");
        for (status, resumable) in [
            ("WaitingForUser", false),
            ("Cancelled", true),
            ("Failed", true),
            ("Activated", true),
            ("Unsupported", true),
            ("BudgetExhausted", true),
        ] {
            show_question(&app, &blocker);
            assert!(app.get_adaptation_awaiting_input());
            app.set_adaptation_answer("上次填写的说明".into());
            let result = json!({"status":status,"blocker":blocker});
            RecognitionView::new(&BTreeMap::new(), None, &Value::Null, &result)
                .apply(&app, resumable);
            assert!(!app.get_adaptation_awaiting_input(), "{status}");
            assert!(app.get_adaptation_question().is_empty());
            assert!(app.get_adaptation_answer().is_empty());
            assert_eq!(app.get_adaptation_question_options().row_count(), 0);
            assert_eq!(app.get_can_resume_adaptation(), resumable);
        }
    }

    #[test]
    fn single_choice_is_ready_for_immediate_submission_and_survives_refresh() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        install_callbacks(&ui);
        let app = ui.global::<App>();
        let mut blocker = choice_question("single");
        show_question(&app, &blocker);
        assert!(app.get_adaptation_awaiting_input());
        app.set_adaptation_answer(" 已重启 ".into());
        assert!(Answer::capture(&app).instruction().is_err());
        app.invoke_select_adaptation_option(0);
        app.invoke_select_adaptation_option(1);
        let submitted = Answer::capture(&app);
        let expected = "针对“出现了什么？”的回答：\n- 译文\n补充说明：已重启";
        assert_eq!(submitted.instruction().unwrap(), expected);
        show_question(&app, &blocker);
        assert_eq!(Answer::capture(&app).instruction().unwrap(), expected);

        blocker["question"]["options"][1]["label"] = json!("乱码");
        show_question(&app, &blocker);
        assert!(app.get_adaptation_answer().is_empty());
        assert!(Answer::capture(&app).instruction().is_err());
        assert_eq!(submitted.instruction().unwrap(), expected);
        app.invoke_select_adaptation_option(1);
        blocker["question"]["options"][1]["id"] = json!("c");
        show_question(&app, &blocker);
        assert!(Answer::capture(&app).instruction().is_err());
    }

    #[test]
    fn multiple_choices_keep_display_order_and_reset_with_a_new_task() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let app = ui.global::<App>();
        let mut blocker = choice_question("multiple");
        show_question(&app, &blocker);
        let model = app.get_adaptation_question_options();
        for index in [1, 0] {
            let mut option = model.row_data(index).unwrap();
            option.selected = true;
            model.set_row_data(index, option);
        }
        show_question(&app, &blocker);
        assert_eq!(
            Answer::capture(&app).instruction().unwrap(),
            "针对“出现了什么？”的回答：\n- 原文\n- 译文"
        );
        Question::apply(None, &app);
        show_question(&app, &blocker);
        assert!(Answer::capture(&app).instruction().is_err());
        blocker["question"]["required"] = json!(false);
        show_question(&app, &blocker);
        assert_eq!(
            Answer::capture(&app).instruction().unwrap(),
            "针对“出现了什么？”的回答：\n- 未选择任何选项"
        );
        clear(&app);
        assert!(!app.get_adaptation_awaiting_input());
        assert_eq!(app.get_adaptation_question_options().row_count(), 0);
    }

    #[test]
    fn legacy_questions_accept_text_and_do_not_leak_it_to_another_question() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let app = ui.global::<App>();
        let legacy = json!({"kind":"needs_input","nextAction":"请描述现象"});
        show_question(&app, &legacy);
        assert_eq!(app.get_adaptation_question(), "请描述现象");
        assert!(Answer::capture(&app).instruction().is_err());
        app.set_adaptation_answer("  对白正常。\n".into());
        show_question(&app, &legacy);
        assert_eq!(Answer::capture(&app).instruction().unwrap(), "对白正常。");
        let optional = json!({
            "kind":"needs_input","question":{"type":"text","prompt":"还有补充吗？","required":false}
        });
        show_question(&app, &optional);
        assert_eq!(
            Answer::capture(&app).instruction().unwrap(),
            "用户未补充其他信息。"
        );
        app.set_adaptation_answer("补充说明".into());
        show_question(&app, &json!({"kind":"unsupported","nextAction":"更新资源"}));
        assert!(!app.get_adaptation_awaiting_input());
        assert!(app.get_adaptation_answer().is_empty());
    }
}
