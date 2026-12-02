use std::{
    net::{Ipv4Addr, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    time::Duration,
};

use jiff::{Timestamp, tz::Offset};
use rmcp::{
    ServiceExt,
    model::CallToolRequestParams,
    transport::{
        StreamableHttpClientTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use uuid::Uuid;

struct TestApp(Child);

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn test_app(directory: &Path) -> Command {
    let mut command = escargot::CargoBuild::new()
        .example("mcp-test-app")
        .current_release()
        .arg("--locked")
        .run()
        .unwrap()
        .command();
    command.arg(directory).env("TZ", "UTC");
    command
}

#[test]
fn menu_actions_respect_alarm_intent_and_protection() {
    let directory = tempfile::tempdir().unwrap();
    let output = test_app(directory.path())
        .args(["--check-menu", "-mcpDisabled", "YES"])
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "native menu test exited with {}",
        output.status
    );
    assert!(
        output.stdout.ends_with(b"Menu checks passed\n"),
        "app quit before finishing the menu checks"
    );
}

#[tokio::test]
async fn alarm_tools_manage_the_running_apps_schedule() {
    let directory = tempfile::tempdir().unwrap();
    let mut command = test_app(directory.path());
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let app = TestApp(
        command
            .args([
                "-mcpPort",
                &port.to_string(),
                "-mcpDisabled",
                "NO",
                "-alarmProtectionDisabled",
                "NO",
                "-preRingLockSeconds",
                "43200",
            ])
            .spawn()
            .unwrap(),
    );
    // A different local server may have claimed the port between bind and launch.
    tokio::time::timeout(Duration::from_secs(10), async {
        let pid = app.0.id().to_string();
        let address = format!("-i4TCP@127.0.0.1:{port}");
        while !Command::new("/usr/sbin/lsof")
            .args(["-nP", "-a", "-p", &pid, &address, "-sTCP:LISTEN", "-t"])
            .output()
            .unwrap()
            .status
            .success()
        {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("test app did not bind its port");
    tokio::time::timeout(Duration::from_secs(10), exercise_tools(port))
        .await
        .expect("MCP client timed out");
}

async fn exercise_tools(port: u16) {
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let config =
        StreamableHttpClientTransportConfig::with_uri(format!("http://127.0.0.1:{port}/mcp"));
    let transport = StreamableHttpClientTransport::with_client(http, config);
    let client = ().serve(transport).await.unwrap();
    let mut names: Vec<_> = client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "create_alarm",
            "delete_alarm",
            "get_alarm",
            "list_alarms",
            "update_alarm"
        ]
    );

    let call = async |name: &'static str, args: Value| {
        let request =
            CallToolRequestParams::new(name).with_arguments(serde_json::from_value(args).unwrap());
        let response = client.call_tool(request).await.unwrap();
        if response.is_error == Some(true) {
            Err(response.content)
        } else {
            Ok(response.structured_content.unwrap())
        }
    };
    let list = async || call("list_alarms", json!({})).await.unwrap()["alarms"].clone();
    assert_eq!(list().await, json!([]));
    // Both enabled test alarms stay hours away from delivery in the test app's zone.
    let utc_hour = Offset::UTC.to_datetime(Timestamp::now()).hour();
    let hour = (utc_hour + 16) % 24;
    let alarm = call(
        "create_alarm",
        json!({"hour": hour, "minute": 15, "enabled": false}),
    )
    .await
    .unwrap();
    let id = Uuid::parse_str(alarm["id"].as_str().unwrap()).unwrap();
    let mut expected = json!({
        "id": id, "hour": hour, "minute": 15,
        "enabled": false, "repeats": true, "last_fired": null
    });
    assert_eq!(alarm, expected);
    assert_eq!(
        call("get_alarm", json!({"id": id})).await.unwrap(),
        expected
    );
    assert_eq!(list().await, json!([expected]));

    let invalid = call(
        "update_alarm",
        json!({"id": id, "hour": 24, "repeats": false}),
    )
    .await;
    assert!(invalid.is_err());
    assert_eq!(list().await, json!([expected]));

    let mut locked = call(
        "create_alarm",
        json!({"hour": (utc_hour + 9) % 24, "minute": 15}),
    )
    .await
    .unwrap();
    let locked_id = Uuid::parse_str(locked["id"].as_str().unwrap()).unwrap();
    for (tool, args) in [
        (
            "update_alarm",
            json!({"id": locked_id, "enabled": false, "repeats": false}),
        ),
        (
            "update_alarm",
            json!({"id": locked_id, "hour": (utc_hour + 10) % 24}),
        ),
        (
            "update_alarm",
            json!({"id": locked_id, "minute": 14, "repeats": false}),
        ),
        ("delete_alarm", json!({"id": locked_id})),
    ] {
        assert!(call(tool, args).await.is_err(), "{tool} bypassed the lock");
        assert_eq!(list().await, json!([expected, locked]));
    }

    locked["repeats"] = json!(false);
    assert_eq!(
        call("update_alarm", json!({"id": locked_id, "repeats": false}))
            .await
            .unwrap(),
        locked
    );
    assert_eq!(
        call(
            "update_alarm",
            json!({"id": locked_id, "hour": locked["hour"], "minute": 15})
        )
        .await
        .unwrap(),
        locked
    );
    expected["minute"] = json!(30);
    expected["enabled"] = json!(true);
    assert_eq!(
        call(
            "update_alarm",
            json!({"id": id, "minute": 30, "enabled": true})
        )
        .await
        .unwrap(),
        expected
    );
    assert_eq!(
        call("delete_alarm", json!({"id": id})).await.unwrap(),
        expected
    );
    assert_eq!(list().await, json!([locked]));
    assert!(call("get_alarm", json!({"id": id})).await.is_err());
    client.cancel().await.unwrap();
}
