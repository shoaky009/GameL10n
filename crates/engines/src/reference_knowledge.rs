//! Local reference guidance shared by adaptation discovery and the reference catalog.
use serde_json::Value;
use std::sync::LazyLock;

static KNOWLEDGE: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../references/reference-knowledge.json"))
        .expect("valid bundled reference knowledge")
});

pub(crate) fn knowledge() -> &'static Value {
    &KNOWLEDGE
}

pub(crate) fn guidance_note(id: &str) -> &'static str {
    knowledge()["guidance"]
        .as_array()
        .expect("bundled guidance entries")
        .iter()
        .find(|entry| entry["id"] == id)
        .and_then(|entry| entry["note"].as_str())
        .expect("registered reference guidance note")
}
