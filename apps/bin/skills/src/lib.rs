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
    /// Whether it changes something (files, settings, anything sent):
    /// then it runs only once the user consents.
    pub changes: bool,
    pub run: fn(&Value) -> Result<String, String>,
}

/// A tool's code: its arguments in, its answer or why it failed out.
pub type Run = dyn Fn(&Value) -> Result<String, String>;

/// A tool made while the skill starts, from what is installed: its name
/// and description are not known when it is compiled, and its code is a
/// closure.
pub struct Made {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    /// The program a window asking shows with the answer when this tool
    /// is called (by its name), if any: the model is told then not to
    /// repeat what it shows.
    pub shows: Option<String>,
    pub changes: bool,
    pub run: Box<Run>,
}

impl From<Tool> for Made {
    fn from(tool: Tool) -> Self {
        Made {
            name: tool.name.into(),
            description: tool.description.into(),
            parameters: tool.parameters,
            shows: None,
            changes: tool.changes,
            run: Box::new(tool.run),
        }
    }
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
    serve_made(tools.into_iter().map(Made::from).collect())
}

/// Serves `tools`, made or not, on the endpoint the skill was started
/// with.
pub fn serve_made(tools: Vec<Made>) -> ! {
    let Some(endpoint) = jarvis_native::slot(SLOT_SERVE) else {
        eprintln!("skill: started without an endpoint to serve on");
        std::process::exit(1);
    };
    let description = Value::Array(
        tools
            .iter()
            .map(|tool| {
                let mut described = json!({
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.parameters,
                });
                if let Some(program) = &tool.shows {
                    described["shows"] = json!(program);
                }
                if !tool.changes {
                    described["changes"] = json!(false);
                }
                described
            })
            .collect(),
    )
    .to_string();
    jarvis_native::serve(endpoint, |op, [offset, _, _], data| match op {
        // In parts: many tools do not fit one message.
        skill::DESCRIBE => {
            let bytes = description.as_bytes();
            let start = (offset as usize).min(bytes.len());
            let end = (start + jarvis_native::MESSAGE_DATA_MAX).min(bytes.len());
            (skill::OK, bytes[start..end].to_vec())
        }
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
