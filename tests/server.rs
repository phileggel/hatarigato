//! The server as such: how it greets its client, and how it ends.

mod common;

use std::io::Write;

use common::Server;
use serde_json::json;

#[test]
fn a_client_completes_the_handshake_and_reads_the_list_of_tools() {
    let mut server = Server::start();
    let hello = server.handshake();
    assert_eq!(hello["serverInfo"]["name"], "hatarigato");
    assert_eq!(hello["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(hello["capabilities"]["tools"].is_object(), "{hello}");
    let tools = server.request(2, "tools/list", json!({}))["tools"].clone();
    let names: Vec<_> = tools
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["name"])
        .collect();
    assert_eq!(
        names,
        [
            "capture",
            "capture_calls",
            "capture_changes",
            "capture_code",
            "capture_frames",
            "capture_sound",
            "fast_forward",
            "freeze",
            "hardware",
            "import_state",
            "insert_floppy",
            "load_state",
            "load_symbols",
            "mouse_button",
            "move_mouse",
            "point_mouse",
            "press_key",
            "read_memory",
            "registers",
            "resume",
            "run_until",
            "save_state",
            "script",
            "start",
            "stop",
            "write_memory",
            "write_registers"
        ]
    );
    // Some clients refuse the whole list for a property whose schema is a mere `true`.
    for tool in tools.as_array().unwrap() {
        for schema in [&tool["inputSchema"], &tool["outputSchema"]] {
            for (name, one) in schema["properties"].as_object().into_iter().flatten() {
                assert!(one.is_object(), "{name}: {tool}");
            }
        }
    }
}

#[test]
fn the_program_ends_when_its_client_closes_stdin() {
    let mut server = Server::start();
    server.handshake();
    assert!(server.close_stdin().success());
}

#[test]
fn a_start_that_failed_is_told() {
    for sent in ["", "garbage\n", "{\"jsonrpc\": \"2.0\""] {
        let mut server = Server::start();
        write!(server.stdin.as_mut().unwrap(), "{sent}").unwrap();
        assert!(!server.close_stdin().success(), "{sent}");
        assert!(server.stderr().contains("connection closed"), "{sent}");
    }
}

#[test]
fn a_message_that_cannot_be_read_is_told_and_the_next_is_answered() {
    let mut server = Server::start();
    server.handshake();
    writeln!(server.stdin.as_mut().unwrap(), "{{\"id\": 8").unwrap();
    server.request(9, "ping", json!({}));
    server.close_stdin();
    assert!(server.stderr().contains("unparsable"));
}

#[test]
fn the_program_ends_when_nobody_reads_its_answers() {
    let mut server = Server::start_read_by(".", &[], drop);
    assert!(!server.wait().success());
    assert!(server.stderr().contains("no longer reads"));
}
