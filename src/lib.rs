use base64::prelude::BASE64_STANDARD as b64;
use base64::Engine;
use chrono::Utc;
use serde::Serialize;
use serde_json;
use std::collections::HashMap;
use zed_extension_api as zed;

const ENV_JIRA_URL: &str = "JIRA_URL";
const ENV_JIRA_USER: &str = "JIRA_USER";
const ENV_JIRA_API_TOKEN: &str = "JIRA_API_TOKEN";
const ENV_JIRA_AUTH_TYPE: &str = "JIRA_AUTH_TYPE";
const DEFAULT_ASSIGNEE: &str = "Unassigned";
const COMMAND_NAME: &str = "jira";
const JIRA_API_PATH: &str = "/rest/api/2/issue/";
const JIRA_FIELDS: &str = "summary,description,issuetype,created,reporter,assignee,status,comment";

#[derive(Debug)]
pub enum JiraExtensionError {
    ConfigError(String),
    HttpError(String),
    JsonParseError(String),
    ApiError(String),
    MissingField(String),
}

impl std::fmt::Display for JiraExtensionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConfigError(msg) => write!(f, "Configuration error: {}", msg),
            Self::HttpError(msg) => write!(f, "HTTP request error: {}", msg),
            Self::JsonParseError(msg) => write!(f, "JSON parsing error: {}", msg),
            Self::ApiError(msg) => write!(f, "JIRA API error: {}", msg),
            Self::MissingField(msg) => write!(f, "Missing field: {}", msg),
        }
    }
}

impl std::error::Error for JiraExtensionError {}

// Conversion from other error types to JiraExtensionError
impl From<serde_json::Error> for JiraExtensionError {
    fn from(err: serde_json::Error) -> Self {
        Self::JsonParseError(err.to_string())
    }
}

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

// Types of authentication schemes supported
#[derive(Debug)]
enum AuthType {
    Basic,
    Bearer,
}

impl std::fmt::Display for AuthType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthType::Basic => write!(f, "Basic"),
            AuthType::Bearer => write!(f, "Bearer"),
        }
    }
}

// Container for JIRA connection parameters
#[derive(Debug)]
struct Config {
    jira_url: String,
    jira_username: String,
    jira_api_token: String,
    jira_auth_type: AuthType,
}

impl Config {
    // Create config from environment variables in a worktree
    fn from_worktree(worktree: &zed::Worktree) -> Result<Self, JiraExtensionError> {
        let env_vars: HashMap<String, String> = worktree.shell_env().into_iter().collect();

        let jira_url = env_vars
            .get(ENV_JIRA_URL)
            .ok_or_else(|| JiraExtensionError::ConfigError(format!("{} not set", ENV_JIRA_URL)))?
            .clone();

        let jira_username = env_vars
            .get(ENV_JIRA_USER)
            .ok_or_else(|| JiraExtensionError::ConfigError(format!("{} not set", ENV_JIRA_USER)))?
            .clone();

        let jira_api_token = env_vars
            .get(ENV_JIRA_API_TOKEN)
            .ok_or_else(|| {
                JiraExtensionError::ConfigError(format!("{} not set", ENV_JIRA_API_TOKEN))
            })?
            .clone();

        let jira_auth_type = match env_vars
            .get(ENV_JIRA_AUTH_TYPE)
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| "basic".to_string())
            .as_str()
        {
            "basic" => AuthType::Basic,
            "bearer" => AuthType::Bearer,
            other => {
                return Err(JiraExtensionError::ConfigError(format!(
                    "Unsupported {}: {}",
                    ENV_JIRA_AUTH_TYPE, other
                )));
            }
        };

        Ok(Config {
            jira_url,
            jira_username,
            jira_api_token,
            jira_auth_type,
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
    fn as_string_opt(&self) -> Option<String>;
    fn as_string(&self) -> String;
    fn as_string_or(&self, default: &str) -> String;
    fn get_nested_string_opt(&self, path: &[&str]) -> Option<String>;
    fn get_nested_string(&self, path: &[&str]) -> String;
}

impl ValueExt for serde_json::Value {
    fn as_string_opt(&self) -> Option<String> {
        self.as_str().map(String::from)
    }

    fn as_string(&self) -> String {
        self.as_string_opt().unwrap_or_default()
    }

    fn as_string_or(&self, default: &str) -> String {
        self.as_string_opt().unwrap_or_else(|| default.to_string())
    }

    fn get_nested_string_opt(&self, path: &[&str]) -> Option<String> {
        let mut current = self;
        for &key in path {
            current = match current.get(key) {
                Some(value) => value,
                None => return None,
            }
        }
        current.as_string_opt()
    }

    fn get_nested_string(&self, path: &[&str]) -> String {
        self.get_nested_string_opt(path).unwrap_or_default()
    }
}

// Heavy lifting of fetching a JIRA issue
fn fetch_jira_issue(issue_key: &str, config: &Config) -> Result<String, JiraExtensionError> {
    // Set up and make request
    let url = format!(
        "{}{}{}?fields={}&expand=renderedFields",
        config.base_url(),
        JIRA_API_PATH,
        issue_key,
        JIRA_FIELDS
    );

    let auth_header = match config.jira_auth_type {
        AuthType::Basic => {
            let credentials = format!("{}:{}", config.jira_username, config.jira_api_token);
            format!("{} {}", config.jira_auth_type, b64.encode(credentials))
        }
        AuthType::Bearer => format!("{} {}", config.jira_auth_type, config.jira_api_token),
    };

    let request = zed::http_client::HttpRequest::builder()
        .method(zed::http_client::HttpMethod::Get)
        .url(&url)
        .header("Authorization", &auth_header)
        .build()
        .map_err(|e| JiraExtensionError::HttpError(e.to_string()))?;

    let response =
        zed::http_client::fetch(&request).map_err(|e| JiraExtensionError::HttpError(e.into()))?;

    // Parse and extract data from the response
    let data: serde_json::Value = serde_json::from_slice(&response.body)?;

    if let Some(errors) = data.get("errors") {
        return Err(JiraExtensionError::ApiError(format!(
            "JIRA returned error: {}",
            errors.to_string()
        )));
    }

    let fields = data
        .get("fields")
        .ok_or_else(|| JiraExtensionError::MissingField("fields".to_string()))?;

    let issue = parse_issue_data(issue_key, fields)?;

    serde_json::to_string_pretty(&issue).map_err(|e| e.into())
}

fn parse_issue_data(
    issue_key: &str,
    fields: &serde_json::Value,
) -> Result<JiraIssue, JiraExtensionError> {
    let assignee = fields
        .get("assignee")
        .and_then(|a| a.get("displayName").and_then(|n| n.as_string_opt()))
        .unwrap_or_else(|| DEFAULT_ASSIGNEE.to_string());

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

    Ok(JiraIssue {
        issue_key: issue_key.to_string(),
        issue_type: fields.get_nested_string(&["issuetype", "name"]),
        summary: fields
            .get("summary")
            .ok_or_else(|| JiraExtensionError::MissingField("summary".to_string()))?
            .as_string(),
        description: fields
            .get("description")
            .map_or_else(|| String::new(), |d| d.as_string_or("")),
        created_at: fields
            .get("created")
            .ok_or_else(|| JiraExtensionError::MissingField("created".to_string()))?
            .as_string(),
        reporter: fields.get_nested_string(&["reporter", "displayName"]),
        assignee,
        status: fields.get_nested_string(&["status", "name"]),
        comments,
    })
}

fn format_error_json(message: &str) -> String {
    let error = ErrorResponse {
        error: "Failed to fetch JIRA issue".to_string(),
        details: Some(message.to_string()),
        timestamp: Utc::now().to_rfc3339(),
    };

    serde_json::to_string_pretty(&error).unwrap_or_else(|e| {
        format!(
            "{{ \"error\": \"Failed to fetch JIRA issue\", \"details\": \"Error serializing error response: {}\", \"message\": \"{}\" }}",
            e, message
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
        worktree: Option<&zed::Worktree>,
    ) -> zed::Result<zed::SlashCommandOutput, String> {
        // Validate command name
        if command.name != COMMAND_NAME {
            return Err(format!("Unexpected command: {}", command.name));
        }

        // Extract and validate issue key
        let issue_key = args
            .first()
            .ok_or_else(|| "Please provide a JIRA issue key".to_string())?
            .trim();

        if issue_key.is_empty() {
            return Err("JIRA issue key cannot be empty".to_string());
        }

        // Get worktree for configuration
        let tree = worktree.ok_or("Missing worktree")?;

        // Load configuration
        let config = match Config::from_worktree(tree) {
            Ok(config) => config,
            Err(e) => return Err(e.to_string()),
        };

        // Fetch the JIRA issue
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
