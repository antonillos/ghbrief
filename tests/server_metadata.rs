use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

#[test]
fn initialize_advertises_the_embedded_server_icon() {
    let mut child = Command::new(env!("CARGO_BIN_EXE_ghbrief"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "server-metadata-test", "version": "1"}
        }
    });
    writeln!(stdin, "{request}").unwrap();

    let mut response = String::new();
    let read = BufReader::new(child.stdout.take().unwrap()).read_line(&mut response);
    drop(stdin);
    child.wait().unwrap();
    assert_ne!(
        read.unwrap(),
        0,
        "server exited before replying to initialize"
    );

    let response: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(response["id"], 1);
    let result = &response["result"];
    assert_eq!(result["protocolVersion"], "2025-11-25");
    assert!(result["capabilities"]["tools"].is_object());
    let info = &result["serverInfo"];
    assert_eq!(info["name"], "ghbrief");
    assert_eq!(info["version"], env!("CARGO_PKG_VERSION"));

    let icons = info["icons"].as_array().unwrap();
    assert_eq!(icons.len(), 1);
    let icon = &icons[0];
    assert_eq!(icon["mimeType"], "image/svg+xml");
    assert_eq!(icon["sizes"], json!(["any"]));
    let payload = icon["src"]
        .as_str()
        .unwrap()
        .strip_prefix("data:image/svg+xml;base64,")
        .unwrap();
    assert_eq!(
        STANDARD.decode(payload).unwrap(),
        include_bytes!("../mcp-icon.svg")
    );
}
