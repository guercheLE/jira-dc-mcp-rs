// Test helpers outside #[test] fns are not covered by clippy.toml's
// allow-unwrap-in-tests.
#![allow(clippy::unwrap_used)]

// End-to-end contract tests: spawns the real binary with `start` (stdio
// transport), talks MCP to it as a client over the child's stdin/stdout, and
// points the `call` tool at a wiremock server standing in for the upstream
// API. Covers what the in-process tests in `core::mcp_server` can't: the
// binary's own bootstrap (config cascade, logger on stderr so stdout stays
// clean JSON-RPC, store resolution), and the exact HTTP request `call`
// sends (method, path-param substitution, auth header) plus how upstream
// failures surface as tool errors.

use std::process::Stdio;
use std::time::Duration;

use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use rmcp::service::RunningService;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const BIN: &str = env!("CARGO_BIN_EXE_jira-dc-mcp");
const ENV_PREFIX: &str = "JIRA_DC_MCP";
/// A GET operation with no parameters.
const PLAIN_OP: (&str, &str) = ("getEmailTypes", "/api/2/email-templates/types");
/// A GET operation with exactly one path parameter: (operation_id,
/// parameter name, value sent, path the upstream must receive).
const PATH_OP: (&str, &str, &str, &str) = (
    "getSharePermissions",
    "id",
    "10001",
    "/api/2/filter/10001/permission",
);
const TOKEN: &str = "contract-test-token";

struct Session {
    client: RunningService<RoleClient, ()>,
    child: Child,
    _home: tempfile::TempDir,
}

async fn start_server(upstream: &str) -> Session {
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(BIN);
    // Drop only this server's own settings from the inherited env. A full
    // `env_clear()` would also strip `SystemRoot`, without which Winsock
    // can't open sockets on Windows.
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with(&format!("{ENV_PREFIX}_")))
        {
            command.env_remove(name);
        }
    }
    command
        .arg("start")
        // Isolates the config cascade's home layer and the credential file
        // fallback from the developer's real setup.
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(format!("{ENV_PREFIX}_URL"), upstream)
        .env(format!("{ENV_PREFIX}_AUTH_METHOD"), "pat")
        .env(format!("{ENV_PREFIX}_TOKEN"), TOKEN)
        .env(format!("{ENV_PREFIX}_RETRY_ATTEMPTS"), "0")
        .env(format!("{ENV_PREFIX}_LOG_LEVEL"), "warn")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    let mut child = command.spawn().expect("server binary should start");
    let stdout = child.stdout.take().unwrap();
    let stdin = child.stdin.take().unwrap();
    let client = tokio::time::timeout(Duration::from_secs(60), ().serve((stdout, stdin)))
        .await
        .expect("MCP initialize handshake timed out")
        .expect("MCP initialize handshake failed");
    Session {
        client,
        child,
        _home: home,
    }
}

async fn call(session: &Session, operation_id: &str, arguments: Value) -> CallToolResult {
    let params = CallToolRequestParams::new("call").with_arguments(
        json!({ "operation_id": operation_id, "arguments": arguments })
            .as_object()
            .unwrap()
            .clone(),
    );
    tokio::time::timeout(Duration::from_secs(60), session.client.call_tool(params))
        .await
        .expect("call tool timed out")
        .expect("call tool request failed at the protocol level")
}

fn text_of(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

async fn shutdown(session: Session) {
    let Session {
        client, mut child, ..
    } = session;
    drop(client);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = child.kill().await;
}

#[tokio::test]
async fn stdio_smoke_lists_the_tools_and_prompts() {
    let upstream = MockServer::start().await;
    let session = start_server(&upstream.uri()).await;

    let info = session.client.peer_info().expect("server info after init");
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.prompts.is_some());

    let mut tools: Vec<String> = session
        .client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name.to_string())
        .collect();
    tools.sort_unstable();
    assert_eq!(tools, ["call", "get", "search"]);

    let prompts = session.client.list_all_prompts().await.unwrap();
    assert!(!prompts.is_empty());
    // Every advertised prompt renders, with each declared argument filled.
    for prompt in prompts {
        let arguments: serde_json::Map<String, Value> = prompt
            .arguments
            .iter()
            .flatten()
            .map(|arg| (arg.name.clone(), Value::String("example".to_string())))
            .collect();
        let mut params = rmcp::model::GetPromptRequestParams::new(prompt.name.clone());
        if !arguments.is_empty() {
            params = params.with_arguments(arguments);
        }
        let rendered = session.client.get_prompt(params).await.unwrap();
        assert!(
            !rendered.messages.is_empty(),
            "prompt {} is empty",
            prompt.name
        );
    }

    shutdown(session).await;
}

#[tokio::test]
async fn call_sends_the_documented_request_with_the_token() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PLAIN_OP.1))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "contract": "ok" })))
        .expect(1)
        .mount(&upstream)
        .await;
    let session = start_server(&upstream.uri()).await;

    let result = call(&session, PLAIN_OP.0, json!({})).await;
    assert_eq!(result.is_error, Some(false), "{}", text_of(&result));
    assert!(
        text_of(&result).contains("contract"),
        "{}",
        text_of(&result)
    );

    shutdown(session).await;
    upstream.verify().await;
}

#[tokio::test]
async fn call_substitutes_path_parameters() {
    let (operation_id, param, value, expected_path) = PATH_OP;
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(expected_path))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([])))
        .expect(1)
        .mount(&upstream)
        .await;
    let session = start_server(&upstream.uri()).await;

    let result = call(&session, operation_id, json!({ param: value })).await;
    assert_eq!(result.is_error, Some(false), "{}", text_of(&result));

    shutdown(session).await;
    upstream.verify().await;
}

#[tokio::test]
async fn upstream_errors_surface_as_tool_errors() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PLAIN_OP.1))
        .respond_with(ResponseTemplate::new(401).set_body_string("unauthorized"))
        .mount(&upstream)
        .await;
    let session = start_server(&upstream.uri()).await;

    let result = call(&session, PLAIN_OP.0, json!({})).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));
    assert!(text_of(&result).contains("401"), "{}", text_of(&result));

    shutdown(session).await;
}

#[tokio::test]
async fn invalid_arguments_are_rejected_before_any_request() {
    let (operation_id, ..) = PATH_OP;
    let upstream = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&upstream)
        .await;
    let session = start_server(&upstream.uri()).await;

    // Missing the required path parameter.
    let result = call(&session, operation_id, json!({})).await;
    assert_eq!(result.is_error, Some(true), "{}", text_of(&result));

    shutdown(session).await;
    upstream.verify().await;
}

#[tokio::test]
async fn call_cli_subcommand_hits_the_upstream() {
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PLAIN_OP.1))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "contract": "cli" })))
        .expect(1)
        .mount(&upstream)
        .await;
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(BIN);
    for (name, _) in std::env::vars_os() {
        if name
            .to_str()
            .is_some_and(|name| name.starts_with(&format!("{ENV_PREFIX}_")))
        {
            command.env_remove(name);
        }
    }
    let output = command
        .args(["call", PLAIN_OP.0, "--args", "{}"])
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .env(format!("{ENV_PREFIX}_URL"), upstream.uri())
        .env(format!("{ENV_PREFIX}_AUTH_METHOD"), "pat")
        .env(format!("{ENV_PREFIX}_TOKEN"), TOKEN)
        .env(format!("{ENV_PREFIX}_RETRY_ATTEMPTS"), "0")
        .output()
        .await
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("cli"));
    upstream.verify().await;
}
