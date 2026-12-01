use std::{
    net::{Ipv4Addr, TcpListener},
    process::{Child, Command},
    time::Duration,
};

use jiff::ZonedDateTime;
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

#[tokio::test]
async fn alarm_tools_manage_the_running_apps_schedule() {
    let binary = escargot::CargoBuild::new()
        .example("mcp-test-app")
        .current_release()
        .arg("--locked")
        .run()
        .unwrap();
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let directory = tempfile::tempdir().unwrap();
    let app = TestApp(
        binary
            .command()
            .arg(directory.path())
            .args([
                "-mcpPort",
                &port.to_string(),
                "-mcpDisabled",
                "NO",
                "-alarmProtectionDisabled",
                "YES",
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
    let hour = (ZonedDateTime::now().hour() + 12) % 24;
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
    expected["minute"] = json!(30);
    assert_eq!(
        call("update_alarm", json!({"id": id, "minute": 30}))
            .await
            .unwrap(),
        expected
    );
    assert_eq!(
        call("delete_alarm", json!({"id": id})).await.unwrap(),
        expected
    );
    assert_eq!(list().await, json!([]));
    assert!(call("get_alarm", json!({"id": id})).await.is_err());
    client.cancel().await.unwrap();
}
