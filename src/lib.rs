use base64::prelude::BASE64_STANDARD as b64;
use base64::Engine;
use chrono::Utc;
use serde::Serialize;
use serde_json;
use std::collections::HashMap;
use std::error::Error;
use zed_extension_api as zed;

// Representation of a JIRA issue comment
#[derive(Serialize, Debug)]
struct JiraComment {
    timestamp: String,
    author: String,
    body: String,
}

// Representation of a JIRA issue
#[derive(Serialize, Debug)]
struct JiraIssue {
    issue_key: String,
    #[serde(rename = "type")]
    issue_type: String,
    summary: String,
    description: String,
    #[serde(rename = "createdAt")]
    created_at: String,
    reporter: String,
    assignee: String,
    status: String,
    comments: Vec<JiraComment>,
}

// Container for JIRA connection parameters
#[derive(Debug)]
struct Config {
    jira_url: String,
    jira_username: String,
    jira_api_token: String,
}

impl Config {
    fn from_strings(
        jira_url: String,
        jira_username: String,
        jira_api_token: String,
    ) -> Result<Self, Box<dyn Error>> {
        if jira_url.is_empty() {
            return Err("jira_url not provided".into());
        }
        if jira_username.is_empty() {
            return Err("jira_username not provided".into());
        }
        if jira_api_token.is_empty() {
            return Err("jira_api_token not provided".into());
        }

        Ok(Config {
            jira_url,
            jira_username,
            jira_api_token,
        })
    }

    // Get the base URL, ensuring it doesn't end with a slash
    fn base_url(&self) -> String {
        self.jira_url.trim_end_matches('/').to_string()
    }
}

// Format of an error response
#[derive(Serialize, Debug)]
struct ErrorResponse {
    error: String,
    details: Option<String>,
    timestamp: String,
}

// Extension trait for serde_json::Value to make field extraction more idiomatic
trait ValueExt {
    fn as_string(&self) -> String;
    fn as_string_or(&self, default: &str) -> String;
    fn get_nested_string(&self, path: &[&str]) -> String;
}

impl ValueExt for serde_json::Value {
    fn as_string(&self) -> String {
        self.as_str().unwrap_or_default().to_string()
    }

    fn as_string_or(&self, default: &str) -> String {
        self.as_str().unwrap_or(default).to_string()
    }

    fn get_nested_string(&self, path: &[&str]) -> String {
        let mut current = self;
        for &key in path {
            match current.get(key) {
                Some(value) => current = value,
                None => return String::new(),
            }
        }
        current.as_string()
    }
}

// Heavy lifting of fetching a JIRA issue
fn fetch_jira_issue(issue_key: &str, config: &Config) -> Result<String, Box<dyn Error>> {
    // Configure request
    let url = format!(
        "{}/rest/api/2/issue/{}?fields={fields}&expand=renderedFields",
        config.base_url(),
        issue_key,
        fields = "summary,description,issuetype,created,reporter,assignee,status,comment"
    );

    // Encode credentials
    let credentials = b64.encode(format!(
        "{}:{}",
        &config.jira_username, &config.jira_api_token
    ));

    let request = zed::http_client::HttpRequest::builder()
        .method(zed_extension_api::http_client::HttpMethod::Get)
        .url(&url)
        .header("Authorization", format!("Basic {}", credentials))
        .build()?;

    // Make the API request
    let response = zed::http_client::fetch(&request)?;

    // Parse response
    let data: serde_json::Value = serde_json::from_slice(response.body.as_slice())?;
    let fields = &data["fields"];

    // Extract the assignee with functional approach
    let assignee = fields
        .get("assignee")
        .and_then(|a| a.get("displayName").map(|n| n.as_string()))
        .unwrap_or_else(|| "Unassigned".to_string());

    // Extract comments with more functional approach
    let comments = fields
        .get("comment")
        .and_then(|c| c.get("comments").and_then(|a| a.as_array()))
        .map(|comments_arr| {
            comments_arr
                .iter()
                .map(|c| JiraComment {
                    timestamp: c.get_nested_string(&["created"]),
                    author: c.get_nested_string(&["author", "displayName"]),
                    body: c.get_nested_string(&["body"]),
                })
                .collect()
        })
        .unwrap_or_default();

    // Format issue data
    let issue = JiraIssue {
        issue_key: issue_key.to_string(),
        issue_type: fields.get_nested_string(&["issuetype", "name"]),
        summary: fields["summary"].as_string(),
        description: fields["description"].as_string_or(""),
        created_at: fields["created"].as_string(),
        reporter: fields.get_nested_string(&["reporter", "displayName"]),
        assignee,
        status: fields.get_nested_string(&["status", "name"]),
        comments,
    };

    Ok(serde_json::to_string_pretty(&issue)?)
}

// Format error response as JSON
fn format_error_json(message: &str) -> String {
    let error = ErrorResponse {
        error: message.to_string(),
        details: None,
        timestamp: Utc::now().to_rfc3339(),
    };

    serde_json::to_string_pretty(&error).unwrap_or_else(|e| {
        format!(
            "{{ \"error\": \"{}\", \"details\": \"Failed to serialize error: {}\" }}",
            message, e
        )
    })
}

// Handles Zed extension trait implementation
struct JiraSlashCommand;

impl zed::Extension for JiraSlashCommand {
    fn new() -> Self
    where
        Self: Sized,
    {
        JiraSlashCommand {}
    }

    fn run_slash_command(
        &self,
        command: zed::SlashCommand,
        args: Vec<String>,
        _worktree: Option<&zed::Worktree>,
    ) -> zed::Result<zed::SlashCommandOutput, String> {
        if command.name != "jira" {
            return Err(format!("Unexpected command: {}", command.name));
        }

        let issue_key = args
            .first()
            .ok_or_else(|| "Please provide a JIRA issue key".to_string())?;

        let tree = _worktree.ok_or("missing worktree")?;
        let env_vars: HashMap<String, String> = tree.shell_env().into_iter().collect();
        let config = Config::from_strings(
            env_vars["JIRA_URL"].to_owned(),
            env_vars["JIRA_USER"].to_owned(),
            env_vars["JIRA_API_TOKEN"].to_owned(),
        )
        .map_err(|e| format!("Configuration error: {}", e))?;

        match fetch_jira_issue(issue_key, &config) {
            Ok(json) => {
                // Return the JSON as the output
                Ok(zed::SlashCommandOutput {
                    text: json,
                    sections: Vec::new(),
                })
            }
            Err(e) => {
                let error_json = format_error_json(&e.to_string());
                Ok(zed_extension_api::SlashCommandOutput {
                    text: error_json,
                    sections: Vec::new(),
                })
            }
        }
    }
}

zed::register_extension!(JiraSlashCommand);
