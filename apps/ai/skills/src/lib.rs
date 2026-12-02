//! What every skill service shares: serving the skill protocol
//! (`jarvis_proto::skill`) with a list of tools and a function per tool.

pub mod run;

use jarvis_proto::process::SLOT_SERVE;
use jarvis_proto::skill;
use serde_json::{Value, json};

/// One tool: its name, what it does for the model, the JSON Schema of its
/// arguments, and the code.
pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
    pub run: fn(&Value) -> Result<String, String>,
}

/// A schema for arguments that are all strings: `(name, description)`.
pub fn string_parameters(names: &[(&str, &str)]) -> Value {
    let properties: serde_json::Map<String, Value> = names
        .iter()
        .map(|(name, description)| {
            (
                name.to_string(),
                json!({"type": "string", "description": description}),
            )
        })
        .collect();
    let required: Vec<&str> = names.iter().map(|(name, _)| *name).collect();
    json!({"type": "object", "properties": properties, "required": required})
}

pub fn no_parameters() -> Value {
    json!({"type": "object", "properties": {}})
}

/// Serves `tools` on the endpoint the skill was started with.
pub fn serve(tools: Vec<Tool>) -> ! {
    let Some(endpoint) = jarvis_native::slot(SLOT_SERVE) else {
        eprintln!("skill: started without an endpoint to serve on");
        std::process::exit(1);
    };
    let description = Value::Array(
        tools
            .iter()
            .map(|tool| {
                json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                })
            })
            .collect(),
    )
    .to_string();
    jarvis_native::serve(endpoint, |op, _, data| match op {
        skill::DESCRIBE => (skill::OK, description.clone().into_bytes()),
        skill::INVOKE => {
            let call: Value = match serde_json::from_slice(data) {
                Ok(call) => call,
                Err(error) => return (skill::FAILED, format!("not JSON: {error}").into_bytes()),
            };
            let name = call["name"].as_str().unwrap_or("");
            let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
                return (skill::FAILED, format!("no tool named {name}").into_bytes());
            };
            let arguments = call.get("arguments").cloned().unwrap_or(json!({}));
            match (tool.run)(&arguments) {
                Ok(result) => (skill::OK, cut(result).into_bytes()),
                Err(error) => (skill::FAILED, cut(error).into_bytes()),
            }
        }
        _ => (skill::FAILED, b"unknown operation".to_vec()),
    })
}

/// Cuts text to what fits a message.
fn cut(mut text: String) -> String {
    let limit = jarvis_native::MESSAGE_DATA_MAX - 64;
    if text.len() > limit {
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n[cut off]");
    }
    text
}
