use serde_json::{Value, json};

pub(super) const DIALOGUE_FONT_FILE_NAME: &str = "cメッセージ.tjs";

pub(super) fn is_dialogue_font_sample(path: &str, head: &[u8]) -> bool {
    let marker = b"PuppetEngine";
    path
        .rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case(DIALOGUE_FONT_FILE_NAME))
        && !head.contains(&0)
        && head.windows(marker.len()).any(|bytes| bytes == marker)
}

pub(super) fn describe_dialogue_font_sample(path: &str) -> Value {
    let id = "kirikiri-puppet-dialogue-font";
    json!({
        "id":id, "sampleFiles":[path],
        "evidence":"PuppetEngine 对白图层源码候选。用 supports 检查最终 face、测宽和绘制路径。",
        "copyCall":{"tool":"copy_adapter_components","arguments":{"ids":[id]}},
        "nextAction":"匹配后将对白脚本所属 XP3 纳入 requiredFiles，probe.buildHints 设置 usesTargetLanguage=true。build/validate 调用 tools.kirikiri_puppet_font.build(original, request.get('targetLanguage'), changed_dialogue_lines)，回读输出成员比对。简体对白缺字时组件在最终绘制层使用双语微软雅黑。"
    })
}
