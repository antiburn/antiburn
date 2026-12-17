use serde_json::Value;

pub(super) fn collect_private_strings(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::String(value) if !value.is_empty() => output.push(value.clone()),
        Value::Array(values) => {
            for value in values {
                collect_private_strings(value, output);
            }
        }
        Value::Object(values) => {
            for value in values.values() {
                collect_private_strings(value, output);
            }
        }
        _ => {}
    }
}

pub(super) fn collect_tool_private_input(value: &Value, output: &mut Vec<String>) {
    if let Value::Object(values) = value {
        for (key, value) in values {
            if !matches!(key.as_str(), "skill" | "name" | "skill_name" | "skillName") {
                collect_private_strings(value, output);
            }
        }
    } else {
        collect_private_strings(value, output);
    }
}

pub(super) fn collect_private_message_content(value: &Value, output: &mut Vec<String>) {
    match value {
        Value::String(value) if !value.is_empty() => output.push(value.clone()),
        Value::Array(blocks) => {
            for block in blocks {
                for key in ["text", "thinking", "content"] {
                    if let Some(value) = block.get(key) {
                        collect_private_strings(value, output);
                    }
                }
                for key in ["input", "arguments"] {
                    if let Some(value) = block.get(key) {
                        collect_tool_private_input(value, output);
                    }
                }
            }
        }
        _ => {}
    }
}
