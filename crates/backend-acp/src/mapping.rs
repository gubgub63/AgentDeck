//! What the agent says, in the app's own words. Pure functions over JSON.

use agentdeck_core::{
    ApprovalDecision, ApprovalRequest, CompletionItem, CompletionKind, ImageAttachment, ModelInfo, PermissionLevel, TaskItem,
    TaskState, ToolServer,
};
use serde_json::{Value, json};

/// Name and input of a tool call, as the transcript shows those of the other agents.
pub fn tool(call: &Value) -> (String, Value) {
    let title = call["title"].as_str().unwrap_or_default().trim();
    let raw = &call["rawInput"];
    let path = || {
        let given = ["path", "file_path", "filePath"].iter().find_map(|k| raw[*k].as_str());
        given.or(call["locations"][0]["path"].as_str()).unwrap_or(title).to_string()
    };
    match call["kind"].as_str().unwrap_or_default() {
        "execute" => ("Bash".into(), json!({"command": raw["command"].as_str().unwrap_or(title)})),
        "read" => ("Read".into(), json!({"file_path": path()})),
        "edit" | "delete" | "move" => {
            let mut input = json!({"file_path": path()});
            let diff = list(&call["content"]).iter().find(|c| c["type"] == "diff");
            if let Some(diff) = diff {
                input["old_string"] = diff["oldText"].as_str().unwrap_or_default().into();
                input["new_string"] = diff["newText"].as_str().unwrap_or_default().into();
            }
            ("Edit".into(), input)
        }
        "search" => ("Grep".into(), json!({"pattern": title})),
        "fetch" => ("WebFetch".into(), json!({"url": raw["url"].as_str().unwrap_or(title)})),
        _ => ("Outil".into(), json!({"description": title})),
    }
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

/// Text a tool call produced so far.
pub fn output(call: &Value) -> String {
    let text = |c: &Value| c["content"]["text"].as_str().map(str::to_string);
    let said: Vec<String> = list(&call["content"]).iter().filter_map(text).collect();
    if !said.is_empty() {
        return said.join("\n");
    }
    let raw = &call["rawOutput"];
    raw.as_str().or(raw["content"].as_str()).or(raw["output"].as_str()).unwrap_or_default().to_string()
}

pub fn plan(update: &Value) -> Vec<TaskItem> {
    list(&update["entries"])
        .iter()
        .filter_map(|e| Some(TaskItem { text: e["content"].as_str()?.to_string(), state: TaskState::parse(e["status"].as_str()?) }))
        .collect()
}

pub fn commands(update: &Value) -> Vec<CompletionItem> {
    list(&update["availableCommands"])
        .iter()
        .filter_map(|c| {
            let name = c["name"].as_str()?.trim_start_matches('/').to_string();
            Some(CompletionItem {
                kind: CompletionKind::Command,
                description: c["description"].as_str().unwrap_or_default().to_string(),
                argument_hint: c["input"]["hint"].as_str().map(str::to_string),
                insert: format!("/{name} "),
                name,
                status: None,
            })
        })
        .collect()
}

/// How the agent wants to be told which model to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSwitch {
    SetModel,
    /// Id of the configuration option.
    Option(String),
}

/// The models of a session, the one in use, and how to change it.
pub fn models(session: &Value) -> Option<(Vec<ModelInfo>, String, ModelSwitch)> {
    let info = |id: &str, name: Option<&str>, current: &str| ModelInfo {
        id: id.into(),
        display_name: name.unwrap_or(id).into(),
        is_default: id == current,
        efforts: Vec::new(),
    };
    let native = &session["models"];
    if let Some(current) = native["currentModelId"].as_str() {
        let models = list(&native["availableModels"])
            .iter()
            .filter_map(|m| Some(info(m["modelId"].as_str()?, m["name"].as_str(), current)))
            .collect();
        return Some((models, current.into(), ModelSwitch::SetModel));
    }
    let option = list(&session["configOptions"]).iter().find(|o| o["category"] == "model" || o["id"] == "model")?;
    let current = option["currentValue"].as_str()?;
    // Values come flat, or by group.
    let values = list(&option["options"]).iter().flat_map(|o| match o["options"].as_array() {
        Some(group) => group.as_slice(),
        None => std::slice::from_ref(o),
    });
    let models = values.filter_map(|o| Some(info(o["value"].as_str()?, o["name"].as_str(), current))).collect();
    Some((models, current.into(), ModelSwitch::Option(option["id"].as_str()?.into())))
}

/// Id of the mode in which the agent only plans (`plan`), or of its usual one.
pub fn mode(session: &Value, plan: bool) -> Option<String> {
    let ids: Vec<&str> = list(&session["modes"]["availableModes"]).iter().filter_map(|m| m["id"].as_str()).collect();
    // Some ids are addresses: `https://.../session-modes#plan`.
    let named = |name: &str| ids.iter().find(|id| id.rsplit(['#', '/']).next() == Some(name));
    let found = if plan { named("plan") } else { named("agent").or_else(|| named("default")) };
    found.map(|id| id.to_string())
}

pub fn servers(servers: &[ToolServer]) -> Value {
    let one = |s: &ToolServer| {
        let env: Vec<Value> = s.env.iter().map(|(k, v)| json!({"name": k, "value": v})).collect();
        json!({"name": s.name, "command": s.command, "args": s.args, "env": env})
    };
    servers.iter().map(one).collect()
}

pub fn prompt(text: &str, images: &[ImageAttachment]) -> Value {
    let mut blocks = Vec::new();
    if !text.trim().is_empty() {
        blocks.push(json!({"type": "text", "text": text}));
    }
    for image in images {
        if let Ok(bytes) = std::fs::read(&image.path) {
            blocks.push(json!({"type": "image", "mimeType": image.media_type, "data": agentdeck_claude::base64_encode(&bytes)}));
        }
    }
    Value::Array(blocks)
}

pub fn approval(id: &str, params: &Value) -> ApprovalRequest {
    let (tool, input) = tool(&params["toolCall"]);
    let words = ["command", "file_path", "pattern", "url", "description"].iter().find_map(|k| input[*k].as_str());
    ApprovalRequest { request_id: id.into(), tool, description: words.unwrap_or_default().to_string(), input }
}

/// Whether `level` lets this call run without the user.
pub fn is_free(level: PermissionLevel, params: &Value) -> bool {
    match level {
        PermissionLevel::AllowAll => true,
        PermissionLevel::AcceptEdits => params["toolCall"]["kind"] == "edit",
        PermissionLevel::Ask | PermissionLevel::Plan => false,
    }
}

/// The answer to a permission request: one of the options the agent gave.
pub fn outcome(decision: &ApprovalDecision, params: &Value) -> Value {
    let wanted: &[&str] = match decision {
        ApprovalDecision::Allow => &["allow_once", "allow_always"],
        ApprovalDecision::AllowForSession => &["allow_always", "allow_once"],
        ApprovalDecision::Deny { .. } | ApprovalDecision::Answer { .. } => &["reject_once", "reject_always"],
    };
    let options = list(&params["options"]);
    let found = wanted.iter().find_map(|kind| options.iter().find(|o| o["kind"] == *kind));
    match found.and_then(|o| o["optionId"].as_str()) {
        Some(id) => json!({"outcome": {"outcome": "selected", "optionId": id}}),
        None => json!({"outcome": {"outcome": "cancelled"}}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_take_the_names_the_transcript_knows() {
        let run = json!({"title": "Run tests", "kind": "execute", "rawInput": {"command": "npm test"}});
        assert_eq!(tool(&run), ("Bash".into(), json!({"command": "npm test"})));
        let edit = json!({"title": "Edit", "kind": "edit", "locations": [{"path": "/a.rs"}],
            "content": [{"type": "diff", "path": "/a.rs", "oldText": "a", "newText": "b"}]});
        assert_eq!(tool(&edit), ("Edit".into(), json!({"file_path": "/a.rs", "old_string": "a", "new_string": "b"})));
        assert_eq!(tool(&json!({"title": "Think"})), ("Outil".into(), json!({"description": "Think"})));
        assert_eq!(output(&json!({"content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]})), "ok");
        assert_eq!(output(&json!({"rawOutput": {"content": "42"}})), "42");
    }

    #[test]
    fn models_come_from_either_place() {
        let native = json!({"models": {"currentModelId": "b", "availableModels": [{"modelId": "a", "name": "A"}, {"modelId": "b"}]}});
        let (list, current, how) = models(&native).unwrap();
        assert_eq!((list.len(), list[0].display_name.as_str(), list[1].is_default), (2, "A", true));
        assert_eq!((current.as_str(), how), ("b", ModelSwitch::SetModel));
        let option = json!({"configOptions": [{"id": "mode"}, {"id": "llm", "category": "model", "currentValue": "x",
            "options": [{"name": "Group", "options": [{"value": "x", "name": "X"}]}, {"value": "y", "name": "Y"}]}]});
        let (list, _, how) = models(&option).unwrap();
        assert_eq!((list.len(), how), (2, ModelSwitch::Option("llm".into())));
        assert_eq!(models(&json!({"configOptions": [{"id": "mode"}]})), None);
    }

    #[test]
    fn a_mode_is_found_under_its_address() {
        let session = json!({"modes": {"availableModes": [{"id": "https://x/session-modes#agent"}, {"id": "https://x/session-modes#plan"}]}});
        assert_eq!(mode(&session, true).unwrap(), "https://x/session-modes#plan");
        assert_eq!(mode(&session, false).unwrap(), "https://x/session-modes#agent");
        assert_eq!(mode(&json!({}), true), None);
    }

    #[test]
    fn a_decision_picks_one_of_the_agents_options() {
        let params = json!({"toolCall": {"kind": "edit"}, "options": [
            {"optionId": "always", "kind": "allow_always"}, {"optionId": "once", "kind": "allow_once"}, {"optionId": "no", "kind": "reject_once"}]});
        let picked = |d: &ApprovalDecision| outcome(d, &params)["outcome"]["optionId"].as_str().unwrap().to_string();
        assert_eq!(picked(&ApprovalDecision::Allow), "once");
        assert_eq!(picked(&ApprovalDecision::AllowForSession), "always");
        assert_eq!(picked(&ApprovalDecision::Deny { message: None }), "no");
        assert_eq!(outcome(&ApprovalDecision::Allow, &json!({}))["outcome"]["outcome"], "cancelled");
        assert!(is_free(PermissionLevel::AcceptEdits, &params) && !is_free(PermissionLevel::Ask, &params));
        let command = json!({"toolCall": {"kind": "execute"}});
        assert!(!is_free(PermissionLevel::AcceptEdits, &command) && is_free(PermissionLevel::AllowAll, &command));
    }
}
