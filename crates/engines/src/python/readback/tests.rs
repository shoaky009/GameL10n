use super::*;
use serde_json::{Value, json};

fn original() -> Arc<ExtractionResult> {
    Arc::new(
        serde_json::from_value(json!({
            "units": (0..4).map(|i| json!({
                "id": i.to_string(), "resourcePath": "script.bin", "locator": i.to_string(),
                "context": "scene", "sourceText": format!("line {i} [name]"), "speaker": "A",
                "protectedTokens": ["[name]"]
            })).collect::<Vec<_>>(),
            "warnings": ["original"]
        }))
        .unwrap(),
    )
}

fn response(original: &ExtractionResult) -> Value {
    json!({
        "protocolVersion": 1, "extraction": original, "success": true,
        "unknown": {"units": [1,2]}, "validationContextVersion": 1
    })
}

#[test]
fn only_matching_units_order_and_warnings_share_the_original() {
    let source = original();
    let mut value = response(&source);
    let read = |v: &Value| {
        ReadResponse::read(
            v.to_string().as_bytes(),
            Some(ExpectedExtraction::original(Arc::clone(&source))),
        )
        .unwrap()
    };
    let result = read(&value);
    assert!(result.header.success);
    assert_eq!(result.header.validation_context_version, Some(1));
    let Some(Extracted::Matched(expected)) = result.extraction else {
        panic!("expected reuse")
    };
    assert!(Arc::ptr_eq(&source, &expected.original));
    value["extraction"]["units"]
        .as_array_mut()
        .unwrap()
        .swap(2, 3);
    let Some(Extracted::Full(reordered)) = read(&value).extraction else {
        panic!("expected reordered units")
    };
    assert_eq!(reordered.units[2].id, "3");
    let mut value = response(&source);
    value["extraction"]["warnings"] = json!(["new"]);
    let Some(Extracted::Full(changed)) = read(&value).extraction else {
        panic!("expected new warnings")
    };
    assert_eq!(changed.units, source.units);
    assert_eq!(changed.warnings, ["new"]);
}

#[test]
fn a_late_mismatch_restores_actual_translations_and_the_remaining_units() {
    let source = original();
    let mut value = response(&source);
    let read = |v: &Value, translation: &str| {
        let expected = ExpectedExtraction {
            original: Arc::clone(&source),
            translations: Some(Arc::new(BTreeMap::from([("0".into(), translation.into())]))),
        };
        ReadResponse::read(v.to_string().as_bytes(), Some(expected)).unwrap()
    };
    let translated = "你好 [name]";
    value["extraction"]["units"][0]["sourceText"] = json!(translated);
    assert!(matches!(
        read(&value, translated).extraction,
        Some(Extracted::Matched(_))
    ));
    for (field, replacement) in [
        ("id", json!("different")),
        ("context", json!("different")),
        ("speaker", json!("different")),
        ("kind", json!("different")),
        ("locator", json!("different")),
        ("sharedTextGroup", json!("different")),
        ("resourcePath", json!("different")),
        ("sourceText", json!("different [name]")),
        ("protectedTokens", json!(["name"])),
    ] {
        let mut changed = value.clone();
        changed["extraction"]["units"][2][field] = replacement;
        let Some(Extracted::Full(actual)) = read(&changed, translated).extraction else {
            panic!("{field}")
        };
        assert_eq!(
            actual,
            serde_json::from_value(changed["extraction"].clone()).unwrap(),
            "{field}"
        );
    }
    value["extraction"]["units"].as_array_mut().unwrap().pop();
    let Some(Extracted::Full(short)) = read(&value, translated).extraction else {
        panic!("missing unit")
    };
    assert_eq!(short.units.len(), 3);
    assert_eq!(short.units[0].source_text, translated);
    for invalid in ["   ", "no placeholder"] {
        let mut value = response(&source);
        value["extraction"]["units"][0]["sourceText"] = json!(invalid);
        assert!(matches!(
            read(&value, invalid).extraction,
            Some(Extracted::Full(_))
        ));
    }
}

#[test]
fn response_fields_and_json_errors_follow_the_normal_decoder() {
    let source = original();
    let read = |json: &str| {
        ReadResponse::read(
            json.as_bytes(),
            Some(ExpectedExtraction::original(Arc::clone(&source))),
        )
    };
    for json in [
        r#"{"protocolVersion":1,"success":false,"error":"failed","extraction":null}"#,
        r#"{"protocolVersion":1,"success":true}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":{"warnings":[],"units":[]}}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":[[],[]]}"#,
        r#"[1,true]"#,
    ] {
        let plain: AdapterResponse = serde_json::from_str(json).unwrap();
        assert_eq!(
            serde_json::to_value(read(json).unwrap().into_response()).unwrap(),
            serde_json::to_value(plain).unwrap()
        );
    }
    for json in [
        r#"{"protocolVersion":1,"success":true,"extraction":null,"extraction":null}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":{"units":[],"units":[]}}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":{"units":[],"warnings":[],"warnings":[]}}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":{"warnings":[]}}"#,
        r#"{"protocolVersion":1,"success":true,"extraction":{"units":[{}]}}"#,
        r#"{"protocolVersion":1,"success":true,"success":false}"#,
        &format!("{}trailing", response(&source)),
    ] {
        assert!(serde_json::from_str::<AdapterResponse>(json).is_err());
        assert!(read(json).is_err(), "{json}");
    }
}
